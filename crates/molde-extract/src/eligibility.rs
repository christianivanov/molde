//! The eligibility check of SPEC §5.1.2: can the harness generate, pass and compare this type?
//!
//! Eligible types are built from primitives, `String`, `Vec<T>`, `Option<T>`, `Result<T, E>`,
//! tuples, arrays, `HashMap`/`BTreeMap`/`HashSet`/`BTreeSet`, and user types that are fully public
//! or derive both `Serialize` and `Deserialize`. Shared references to eligible types are eligible
//! too (`&str` and `&[T]` included): the harness owns the value and lends it.
//!
//! Names are resolved simply: a path is a user type or alias if the crate defines one with the
//! same last segment, unless it is qualified with `std`, `core` or `alloc`. When several
//! definitions share a name, all of them must be eligible.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use quote::ToTokens;
use syn::visit_mut::{self, VisitMut};
use syn::{Fields, GenericArgument, GenericParam, PathArguments, Type, TypePath, Visibility};

use crate::attrs::{derives_serde, is_non_exhaustive};
use crate::index::{Index, TypeDefKind};

/// How deep type aliases may expand into each other before we give up.
pub(crate) const MAX_ALIAS_DEPTH: u32 = 32;

const PRIMITIVES: &[&str] = &[
    "bool", "char", "str", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16",
    "u32", "u64", "u128", "usize",
];

/// Why a type is not eligible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeProblem {
    /// The offending type, as written.
    pub ty: String,
    pub kind: ProblemKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemKind {
    MutableReference,
    RawPointer,
    FnPointer,
    ImplTrait,
    TraitObject,
    Never,
    Macro,
    /// `str` or `[T]` not behind a reference.
    Unsized,
    /// `<T as Trait>::Assoc`.
    QualifiedPath,
    /// Neither a supported standard type nor a type defined in the crate.
    Unsupported,
    /// A supported type with the wrong generic arguments, such as `io::Result<T>` (one argument
    /// where `Result` takes two) or a `HashMap` with a custom hasher.
    UnsupportedArguments,
    /// A struct or enum of the crate with generic parameters.
    GenericUserType,
    /// A struct or enum of the crate that has no public path.
    PrivateUserType,
    /// A struct with a private field, that does not derive `Serialize` and `Deserialize`.
    PrivateField {
        field: String,
    },
    /// `#[non_exhaustive]` on the type or a variant, without the serde derives.
    NonExhaustive,
    /// A field of a user type is not eligible.
    Field {
        field: String,
        problem: Box<TypeProblem>,
    },
    /// A type alias that expands too deeply, probably into itself.
    RecursiveAlias,
}

impl fmt::Display for TypeProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ty = &self.ty;
        match &self.kind {
            ProblemKind::MutableReference => write!(f, "`{ty}` is a mutable reference"),
            ProblemKind::RawPointer => write!(f, "`{ty}` is a raw pointer"),
            ProblemKind::FnPointer => write!(f, "`{ty}` is a function pointer"),
            ProblemKind::ImplTrait => write!(f, "`{ty}` is an `impl Trait` type"),
            ProblemKind::TraitObject => write!(f, "`{ty}` is a trait object"),
            ProblemKind::Never => write!(f, "`{ty}` is the never type"),
            ProblemKind::Macro => write!(f, "`{ty}` is a macro"),
            ProblemKind::Unsized => write!(f, "`{ty}` is unsized and not behind a reference"),
            ProblemKind::QualifiedPath => write!(f, "`{ty}` is a qualified path"),
            ProblemKind::Unsupported => write!(f, "`{ty}` is not a supported type"),
            ProblemKind::UnsupportedArguments => {
                write!(f, "`{ty}` has unsupported generic arguments")
            }
            ProblemKind::GenericUserType => write!(f, "`{ty}` is a generic type"),
            ProblemKind::PrivateUserType => {
                write!(f, "`{ty}` is not reachable from outside the crate")
            }
            ProblemKind::PrivateField { field } => write!(
                f,
                "`{ty}` has a private field `{field}` and does not derive Serialize and Deserialize"
            ),
            ProblemKind::NonExhaustive => write!(
                f,
                "`{ty}` is non-exhaustive and does not derive Serialize and Deserialize"
            ),
            ProblemKind::Field { field, problem } => {
                write!(f, "`{ty}` has field `{field}`, and {problem}")
            }
            ProblemKind::RecursiveAlias => write!(f, "`{ty}` is a type alias that never ends"),
        }
    }
}

fn problem(ty: &impl ToTokens, kind: ProblemKind) -> TypeProblem {
    TypeProblem {
        ty: tokens_to_string(ty),
        kind,
    }
}

/// Prints tokens the way a person would write them: `Vec<&str>`, not `Vec < & str >`.
pub(crate) fn tokens_to_string(tokens: &impl ToTokens) -> String {
    let raw = tokens.to_token_stream().to_string();
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let prev = i.checked_sub(1).and_then(|p| chars.get(p)).copied();
            let next = chars.get(i + 1).copied();
            let glue_after = prev.is_some_and(|p| "<&([:*!".contains(p));
            let glue_before = next.is_some_and(|n| "<>,;)]:(".contains(n));
            if glue_after || glue_before {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// Checks types, remembering the verdict for each user type.
pub(crate) struct Checker<'i, 'a> {
    index: &'i Index<'a>,
    verdicts: BTreeMap<usize, Result<(), TypeProblem>>,
    /// User types being checked, to stop at recursive types (`struct Tree(Vec<Tree>)`).
    in_progress: BTreeSet<usize>,
}

impl<'i, 'a> Checker<'i, 'a> {
    pub fn new(index: &'i Index<'a>) -> Self {
        Self {
            index,
            verdicts: BTreeMap::new(),
            in_progress: BTreeSet::new(),
        }
    }

    /// Checks the type of an argument or a return value. `self_ty` is what `Self` means there.
    pub fn check(&mut self, ty: &Type, self_ty: Option<&Type>) -> Result<(), TypeProblem> {
        self.check_type(ty, self_ty, false, 0)
    }

    fn check_type(
        &mut self,
        ty: &Type,
        self_ty: Option<&Type>,
        behind_ref: bool,
        depth: u32,
    ) -> Result<(), TypeProblem> {
        match ty {
            Type::Paren(p) => self.check_type(&p.elem, self_ty, behind_ref, depth),
            Type::Group(g) => self.check_type(&g.elem, self_ty, behind_ref, depth),
            Type::Reference(r) if r.mutability.is_some() => {
                Err(problem(ty, ProblemKind::MutableReference))
            }
            Type::Reference(r) => self.check_type(&r.elem, self_ty, true, depth),
            Type::Slice(_) if !behind_ref => Err(problem(ty, ProblemKind::Unsized)),
            Type::Slice(s) => self.check_type(&s.elem, self_ty, false, depth),
            Type::Array(a) => self.check_type(&a.elem, self_ty, false, depth),
            Type::Tuple(t) => t
                .elems
                .iter()
                .try_for_each(|elem| self.check_type(elem, self_ty, false, depth)),
            Type::Path(p) => self.check_path(ty, p, self_ty, behind_ref, depth),
            Type::Ptr(_) => Err(problem(ty, ProblemKind::RawPointer)),
            Type::FnPtr(_) => Err(problem(ty, ProblemKind::FnPointer)),
            Type::ImplTrait(_) => Err(problem(ty, ProblemKind::ImplTrait)),
            Type::TraitObject(_) => Err(problem(ty, ProblemKind::TraitObject)),
            Type::Never(_) => Err(problem(ty, ProblemKind::Never)),
            Type::Macro(_) => Err(problem(ty, ProblemKind::Macro)),
            _ => Err(problem(ty, ProblemKind::Unsupported)),
        }
    }

    fn check_path(
        &mut self,
        ty: &Type,
        p: &TypePath,
        self_ty: Option<&Type>,
        behind_ref: bool,
        depth: u32,
    ) -> Result<(), TypeProblem> {
        if p.qself.is_some() {
            return Err(problem(ty, ProblemKind::QualifiedPath));
        }
        let segments = &p.path.segments;
        let Some(last) = segments.last() else {
            return Err(problem(ty, ProblemKind::Unsupported));
        };
        let name = last.ident.to_string();
        let single = segments.len() == 1 && p.path.leading_colon.is_none();
        let std_qualified = p.path.leading_colon.is_some()
            || (segments.len() > 1
                && segments.first().is_some_and(|s| {
                    matches!(s.ident.to_string().as_str(), "std" | "core" | "alloc")
                }));

        if single && name == "Self" {
            return match self_ty {
                Some(self_ty) => self.check_type(self_ty, None, behind_ref, depth),
                None => Err(problem(ty, ProblemKind::Unsupported)),
            };
        }
        if !std_qualified {
            let aliases = self.index.aliases_named(&name);
            if !aliases.is_empty() {
                if depth >= MAX_ALIAS_DEPTH {
                    return Err(problem(ty, ProblemKind::RecursiveAlias));
                }
                for alias in aliases {
                    let expanded = expand_alias(alias, &last.arguments)
                        .ok_or_else(|| problem(ty, ProblemKind::UnsupportedArguments))?;
                    self.check_type(&expanded, self_ty, behind_ref, depth + 1)?;
                }
                return Ok(());
            }
            let types = self.index.types_named(&name);
            if !types.is_empty() {
                for &index in types {
                    self.check_user_type(ty, index)?;
                }
                return Ok(());
            }
        }

        let Some(args) = type_arguments(&last.arguments) else {
            return Err(problem(ty, ProblemKind::UnsupportedArguments));
        };
        if PRIMITIVES.contains(&name.as_str()) && (single || std_qualified) {
            return if !args.is_empty() {
                Err(problem(ty, ProblemKind::UnsupportedArguments))
            } else if name == "str" && !behind_ref {
                Err(problem(ty, ProblemKind::Unsized))
            } else {
                Ok(())
            };
        }
        let arity = match name.as_str() {
            "String" => 0,
            "Vec" | "Option" | "HashSet" | "BTreeSet" => 1,
            "Result" | "HashMap" | "BTreeMap" => 2,
            _ => return Err(problem(ty, ProblemKind::Unsupported)),
        };
        if args.len() != arity {
            return Err(problem(ty, ProblemKind::UnsupportedArguments));
        }
        args.iter()
            .try_for_each(|arg| self.check_type(arg, self_ty, false, depth))
    }

    fn check_user_type(&mut self, ty: &Type, index: usize) -> Result<(), TypeProblem> {
        if !self.index.type_def(index).generics().params.is_empty() {
            return Err(problem(ty, ProblemKind::GenericUserType));
        }
        if let Some(verdict) = self.verdicts.get(&index) {
            return verdict.clone();
        }
        if !self.in_progress.insert(index) {
            // Recursive: assume eligible here; the outer check decides.
            return Ok(());
        }
        let verdict = self.user_type_verdict(ty, index);
        self.in_progress.remove(&index);
        // An `Ok` reached inside a cycle rests on an assumption, so only remember it at the top.
        if verdict.is_err() || self.in_progress.is_empty() {
            self.verdicts.insert(index, verdict.clone());
        }
        verdict
    }

    fn user_type_verdict(&mut self, ty: &Type, index: usize) -> Result<(), TypeProblem> {
        let def = self.index.type_def(index);
        if self.index.type_public_path(index).is_none() {
            return Err(problem(ty, ProblemKind::PrivateUserType));
        }
        if derives_serde(def.attrs()) {
            return Ok(());
        }
        if is_non_exhaustive(def.attrs()) {
            return Err(problem(ty, ProblemKind::NonExhaustive));
        }
        let name = def.name.clone();
        let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
        let self_ty: Type = syn::parse_quote!(#ident);
        let field_problem = |field: String, problem: TypeProblem| TypeProblem {
            ty: name.clone(),
            kind: ProblemKind::Field {
                field,
                problem: Box::new(problem),
            },
        };
        match def.kind {
            TypeDefKind::Struct(s) => {
                for (i, field) in s.fields.iter().enumerate() {
                    let field_name = field
                        .ident
                        .as_ref()
                        .map_or_else(|| i.to_string(), ToString::to_string);
                    if !matches!(field.vis, Visibility::Public(_)) {
                        return Err(problem(ty, ProblemKind::PrivateField { field: field_name }));
                    }
                    self.check_type(&field.ty, Some(&self_ty), false, 0)
                        .map_err(|p| field_problem(field_name, p))?;
                }
            }
            TypeDefKind::Enum(e) => {
                for variant in &e.variants {
                    if is_non_exhaustive(&variant.attrs) {
                        return Err(problem(ty, ProblemKind::NonExhaustive));
                    }
                    let fields = match &variant.fields {
                        Fields::Named(named) => named.named.iter().collect(),
                        Fields::Unnamed(unnamed) => unnamed.unnamed.iter().collect(),
                        Fields::Unit => Vec::new(),
                    };
                    for (i, field) in fields.into_iter().enumerate() {
                        let field_name = format!(
                            "{}::{}",
                            variant.ident,
                            field
                                .ident
                                .as_ref()
                                .map_or_else(|| i.to_string(), ToString::to_string)
                        );
                        self.check_type(&field.ty, Some(&self_ty), false, 0)
                            .map_err(|p| field_problem(field_name, p))?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The type arguments of a path segment, skipping lifetimes. `None` if there are arguments of
/// another kind (`Fn(A) -> B`, const generics, associated types).
pub(crate) fn type_arguments(arguments: &PathArguments) -> Option<Vec<&Type>> {
    match arguments {
        PathArguments::None => Some(Vec::new()),
        PathArguments::AngleBracketed(angle) => angle
            .args
            .iter()
            .filter(|arg| !matches!(arg, GenericArgument::Lifetime(_)))
            .map(|arg| match arg {
                GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        PathArguments::Parenthesized(_) => None,
    }
}

/// The alias's type with its type parameters replaced by `arguments`. `None` if they do not fit.
pub(crate) fn expand_alias(alias: &syn::ItemType, arguments: &PathArguments) -> Option<Type> {
    let params: Vec<String> = alias
        .generics
        .params
        .iter()
        .filter_map(|param| match param {
            GenericParam::Type(t) => Some(Some(t.ident.to_string())),
            GenericParam::Lifetime(_) => None,
            // Const parameters cannot be substituted into a type check.
            GenericParam::Const(_) => Some(None),
        })
        .collect::<Option<_>>()?;
    let args = type_arguments(arguments)?;
    if args.len() != params.len() {
        return None;
    }
    let substitutions: BTreeMap<String, Type> =
        params.into_iter().zip(args.into_iter().cloned()).collect();
    let mut ty = (*alias.ty).clone();
    Substitute(&substitutions).visit_type_mut(&mut ty);
    Some(ty)
}

struct Substitute<'s>(&'s BTreeMap<String, Type>);

impl VisitMut for Substitute<'_> {
    fn visit_type_mut(&mut self, ty: &mut Type) {
        if let Type::Path(p) = ty
            && p.qself.is_none()
            && p.path.leading_colon.is_none()
            && p.path.segments.len() == 1
            && let Some(segment) = p.path.segments.first()
            && segment.arguments.is_none()
            && let Some(replacement) = self.0.get(&segment.ident.to_string())
        {
            *ty = replacement.clone();
            return;
        }
        visit_mut::visit_type_mut(self, ty);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::CrateSource;

    /// Checks `ty` in a crate whose `src/lib.rs` is `lib`.
    fn check_in(lib: &str, ty: &str) -> Result<(), String> {
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let index = Index::new(&source);
        let mut checker = Checker::new(&index);
        let ty: Type = syn::parse_str(ty).unwrap();
        checker.check(&ty, None).map_err(|p| p.to_string())
    }

    fn check(ty: &str) -> Result<(), String> {
        check_in("", ty)
    }

    #[test]
    fn std_types_are_eligible() {
        for ty in [
            "u8",
            "f64",
            "bool",
            "char",
            "()",
            "String",
            "&str",
            "&'a str",
            "&[f64]",
            "[u8; 4]",
            "(i32, String, bool)",
            "Vec<Option<u64>>",
            "Result<u64, String>",
            "std::collections::HashMap<String, Vec<u8>>",
            "BTreeMap<u8, BTreeSet<char>>",
            "HashSet<i64>",
            "Option<&str>",
            "&Vec<&[u8]>",
            "std::string::String",
            "::std::vec::Vec<u8>",
            "core::primitive::u8",
        ] {
            assert_eq!(check(ty), Ok(()), "{ty}");
        }
    }

    #[test]
    fn unsupported_types_say_why() {
        for (ty, message) in [
            ("&mut Vec<u8>", "`&mut Vec<u8>` is a mutable reference"),
            ("*const u8", "`*const u8` is a raw pointer"),
            ("fn(u8) -> u8", "is a function pointer"),
            ("impl Iterator<Item = u8>", "is an `impl Trait` type"),
            ("Box<dyn Fn()>", "`Box<dyn Fn()>` is not a supported type"),
            (
                "&dyn std::fmt::Debug",
                "`dyn std::fmt::Debug` is a trait object",
            ),
            ("str", "`str` is unsized"),
            ("[u8]", "`[u8]` is unsized"),
            (
                "std::path::PathBuf",
                "`std::path::PathBuf` is not a supported type",
            ),
            ("chrono::NaiveDate", "is not a supported type"),
            ("<T as Iterator>::Item", "is a qualified path"),
            (
                "io::Result<u8>",
                "`io::Result<u8>` has unsupported generic arguments",
            ),
            ("HashMap<u8, u8, S>", "has unsupported generic arguments"),
            ("Vec", "has unsupported generic arguments"),
            ("u8<u8>", "has unsupported generic arguments"),
            ("Option<Rc<u8>>", "`Rc<u8>` is not a supported type"),
            ("Self", "`Self` is not a supported type"),
        ] {
            let err = check(ty).unwrap_err();
            assert!(err.contains(message), "{ty}: {err}");
        }
    }

    #[test]
    fn fully_public_user_types() {
        let lib = "
            pub struct Point { pub x: f64, pub y: f64 }
            pub struct Meters(pub f64);
            pub struct Unit;
            pub enum Shape { Circle { center: Point, radius: f64 }, Square(Point, f64), Empty }
            pub struct Tree { pub children: Vec<Tree> }
        ";
        for ty in [
            "Point",
            "Meters",
            "Unit",
            "Shape",
            "Vec<Shape>",
            "Tree",
            "crate::Point",
        ] {
            assert_eq!(check_in(lib, ty), Ok(()), "{ty}");
        }
    }

    #[test]
    fn user_types_that_are_not_fully_public() {
        let lib = "
            pub struct Secret { pub a: u8, b: u8 }
            pub struct Wrapped(u8);
            struct Private { pub a: u8 }
            mod hidden { pub struct Hidden; }
            pub struct Generic<T> { pub t: T }
            #[non_exhaustive] pub struct Growing { pub a: u8 }
            pub enum Variants { A, #[non_exhaustive] B { x: u8 } }
            pub struct Holder { pub inner: Secret }
            pub enum Callback { Run(Box<dyn Fn()>) }
        ";
        for (ty, message) in [
            ("Secret", "`Secret` has a private field `b`"),
            ("Wrapped", "`Wrapped` has a private field `0`"),
            (
                "Private",
                "`Private` is not reachable from outside the crate",
            ),
            ("Hidden", "`Hidden` is not reachable"),
            ("Generic<u8>", "`Generic<u8>` is a generic type"),
            ("Growing", "`Growing` is non-exhaustive"),
            ("Variants", "`Variants` is non-exhaustive"),
            (
                "Holder",
                "`Holder` has field `inner`, and `Secret` has a private field `b`",
            ),
            (
                "Callback",
                "`Callback` has field `Run::0`, and `Box<dyn Fn()>` is not a supported",
            ),
        ] {
            let err = check_in(lib, ty).unwrap_err();
            assert!(err.contains(message), "{ty}: {err}");
        }
    }

    #[test]
    fn serde_types_need_not_be_fully_public() {
        let lib = "
            #[derive(Serialize, Deserialize)] pub struct Config { name: String, retries: u8 }
            #[derive(serde::Serialize, serde::Deserialize)] #[non_exhaustive] pub enum Mode { A }
            #[derive(Serialize, Deserialize)] struct NotReachable { a: u8 }
        ";
        assert_eq!(check_in(lib, "Config"), Ok(()));
        assert_eq!(check_in(lib, "Mode"), Ok(()));
        assert!(
            check_in(lib, "NotReachable")
                .unwrap_err()
                .contains("not reachable")
        );
    }

    #[test]
    fn type_aliases_are_expanded() {
        let lib = "
            pub enum Error { Bad }
            pub type Result<T> = std::result::Result<T, Error>;
            pub type Pair<A, B> = (A, B);
            pub type Bytes<'a> = &'a [u8];
            pub type Handler = Box<dyn Fn()>;
            pub type Loop = Loop;
            pub type Sized<const N: usize> = [u8; N];
        ";
        for ty in [
            "Result<u8>",
            "Result<Vec<Error>>",
            "Pair<u8, String>",
            "Bytes<'static>",
        ] {
            assert_eq!(check_in(lib, ty), Ok(()), "{ty}");
        }
        for (ty, message) in [
            ("Handler", "`Box<dyn Fn()>` is not a supported type"),
            (
                "Result<u8, u8>",
                "`Result<u8, u8>` has unsupported generic arguments",
            ),
            ("Result<Box<u8>>", "`Box<u8>` is not a supported type"),
            ("Loop", "`Loop` is a type alias that never ends"),
            ("Sized<4>", "has unsupported generic arguments"),
        ] {
            let err = check_in(lib, ty).unwrap_err();
            assert!(err.contains(message), "{ty}: {err}");
        }
        // Qualified with `std`, `Result` is the standard one.
        assert_eq!(check_in(lib, "std::result::Result<u8, u8>"), Ok(()));
    }

    #[test]
    fn every_type_with_a_shared_name_must_be_eligible() {
        let lib = "pub mod a { pub struct Id(pub u64); } pub mod b { pub struct Id(u64); }";
        assert!(
            check_in(lib, "Id")
                .unwrap_err()
                .contains("private field `0`")
        );
    }

    #[test]
    fn prints_types_compactly() {
        for ty in [
            "Vec<&str>",
            "HashMap<String, Vec<u8>>",
            "&'a [u8; 4]",
            "(u8, &mut String)",
            "Box<dyn Fn(u8) -> u8 + Send>",
            "*const u8",
            "Option<Option<u8>>",
        ] {
            let parsed: Type = syn::parse_str(ty).unwrap();
            assert_eq!(tokens_to_string(&parsed), ty);
        }
    }
}
