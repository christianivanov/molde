//! Target selection (SPEC §5.1.1): `pub` free functions and inherent `pub fn` without `self`,
//! filtered by the `[target]` globs, each with its eligibility (§5.1.2).

use std::fmt;
use std::path::PathBuf;

use syn::{FnArg, GenericParam, ImplItem, Item, Pat, ReturnType, Safety, Signature, Type};

use crate::attrs::is_test_only;
use crate::eligibility::{Checker, TypeProblem, tokens_to_string};
use crate::glob::FnFilter;
use crate::index::{Index, is_pub};
use crate::signature::{FnSignature, signature};
use crate::size::nodes;
use crate::source::CrateSource;

/// A function selected for analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Where it is declared, such as `crate::stats::median` or `crate::geom::Point::new`. This
    /// is the path the `[target]` globs match.
    pub path: String,
    /// How code outside the crate names it, if it can: `pub use` re-exports included.
    pub public_path: Option<String>,
    pub kind: TargetKind,
    /// The file it is declared in, relative to the crate root.
    pub file: PathBuf,
    /// The line of its name in that file.
    pub line: usize,
    /// The column of its name, counted from 1.
    pub column: usize,
    /// The size of its body, in syntax tree nodes: its weight in the crate's index (SPEC §6).
    pub body_nodes: usize,
    pub eligibility: Eligibility,
    /// The types the harness works with: for an eligible target only, and only if they can be
    /// modeled (see [`FnSignature`]); otherwise why not.
    pub signature: Option<Result<FnSignature, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetKind {
    /// A free function.
    Free,
    /// An associated function of an inherent impl, without `self`, such as `Point::new`.
    Associated {
        /// The impl's self type, as written.
        self_ty: String,
    },
}

/// Whether the harness can exercise a target. Ineligible targets are still blanked, so the blank
/// crate stays a coherent exercise, but the diff skips them (SPEC §5.1.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Eligibility {
    Eligible,
    Skipped(Vec<SkipReason>),
}

impl Eligibility {
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The harness cannot name it: no chain of public modules or re-exports reaches it.
    Unreachable,
    Async,
    Unsafe,
    /// It, or its impl block, has type or const parameters.
    Generic,
    /// An argument or the return type is not eligible.
    Type {
        site: Site,
        problem: TypeProblem,
    },
}

/// Where in a signature a type is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Site {
    /// An argument, by its pattern (usually its name).
    Argument(String),
    Return,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("it is not reachable from outside the crate"),
            Self::Async => f.write_str("it is `async`"),
            Self::Unsafe => f.write_str("it is `unsafe`"),
            Self::Generic => f.write_str("it has type or const parameters"),
            Self::Type { site, problem } => write!(f, "{site}: {problem}"),
        }
    }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Argument(name) => write!(f, "argument `{name}`"),
            Self::Return => f.write_str("return type"),
        }
    }
}

/// Selects the target functions of `source` that `filter` matches: module by module in the order of
/// [`CrateSource::modules`], and in item order within a module.
pub fn select(source: &CrateSource, filter: &FnFilter) -> Vec<Target> {
    let index = Index::new(source);
    let mut checker = Checker::new(&index);
    let mut targets = Vec::new();
    for (m, module) in source.modules().iter().enumerate() {
        if module.cfg_test {
            continue;
        }
        for item in &module.items {
            match item {
                Item::Fn(f) if is_pub(&f.vis) && !is_test_only(&f.attrs) => {
                    let name = f.sig.ident.to_string();
                    let path = format!("{}::{name}", module.path_string());
                    if !filter.matches(&path) {
                        continue;
                    }
                    let public_path = index.item_public_path(m, &name).map(str::to_owned);
                    let eligibility =
                        eligibility(&mut checker, &f.sig, public_path.is_some(), false, None);
                    let signature = eligibility
                        .is_eligible()
                        .then(|| signature(&index, &f.sig, None));
                    targets.push(Target {
                        path,
                        public_path,
                        kind: TargetKind::Free,
                        file: module.file.clone(),
                        line: f.sig.ident.span().start().line,
                        column: f.sig.ident.span().start().column + 1,
                        body_nodes: nodes(&f.block),
                        eligibility,
                        signature,
                    });
                }
                Item::Impl(imp) if imp.trait_.is_none() && !is_test_only(&imp.attrs) => {
                    let Some(type_name) = type_name(&imp.self_ty) else {
                        continue;
                    };
                    let resolved = index.resolve_type(m, &type_name);
                    let owner_path = resolved.map_or_else(
                        || format!("{}::{type_name}", module.path_string()),
                        |t| index.declared_type_path(t),
                    );
                    let owner_public = resolved.and_then(|t| index.type_public_path(t));
                    let generic_impl = !imp.generics.params.is_empty();
                    for impl_item in &imp.items {
                        let ImplItem::Fn(f) = impl_item else {
                            continue;
                        };
                        if !is_pub(&f.vis) || f.sig.receiver().is_some() || is_test_only(&f.attrs) {
                            continue;
                        }
                        let name = f.sig.ident.to_string();
                        let path = format!("{owner_path}::{name}");
                        if !filter.matches(&path) {
                            continue;
                        }
                        let public_path = owner_public.map(|p| format!("{p}::{name}"));
                        let eligibility = eligibility(
                            &mut checker,
                            &f.sig,
                            public_path.is_some(),
                            generic_impl,
                            Some(&imp.self_ty),
                        );
                        let signature = eligibility
                            .is_eligible()
                            .then(|| signature(&index, &f.sig, Some(&imp.self_ty)));
                        targets.push(Target {
                            path,
                            public_path,
                            kind: TargetKind::Associated {
                                self_ty: tokens_to_string(&imp.self_ty),
                            },
                            file: module.file.clone(),
                            line: f.sig.ident.span().start().line,
                            column: f.sig.ident.span().start().column + 1,
                            body_nodes: nodes(&f.block),
                            eligibility,
                            signature,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    targets
}

/// The last segment of an impl's self type: `Point` for `impl Point` or `impl geom::Point<T>`.
pub(crate) fn type_name(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(p) if p.qself.is_none() => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

fn eligibility(
    checker: &mut Checker<'_, '_>,
    sig: &Signature,
    reachable: bool,
    generic_impl: bool,
    self_ty: Option<&Type>,
) -> Eligibility {
    let mut reasons = Vec::new();
    if !reachable {
        reasons.push(SkipReason::Unreachable);
    }
    if sig.asyncness.is_some() {
        reasons.push(SkipReason::Async);
    }
    if matches!(sig.safety, Safety::Unsafe(_)) {
        reasons.push(SkipReason::Unsafe);
    }
    let generic_fn = sig
        .generics
        .params
        .iter()
        .any(|p| !matches!(p, GenericParam::Lifetime(_)));
    if generic_impl || generic_fn {
        reasons.push(SkipReason::Generic);
    }
    for input in &sig.inputs {
        if let FnArg::Typed(arg) = input
            && let Err(problem) = checker.check(&arg.ty, self_ty)
        {
            reasons.push(SkipReason::Type {
                site: Site::Argument(pattern_name(&arg.pat)),
                problem,
            });
        }
    }
    if let ReturnType::Type(_, ty) = &sig.output
        && let Err(problem) = checker.check(ty, self_ty)
    {
        reasons.push(SkipReason::Type {
            site: Site::Return,
            problem,
        });
    }
    if reasons.is_empty() {
        Eligibility::Eligible
    } else {
        Eligibility::Skipped(reasons)
    }
}

fn pattern_name(pat: &Pat) -> String {
    match pat {
        Pat::Ident(ident) => ident.ident.to_string(),
        other => tokens_to_string(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(lib: &str) -> Vec<Target> {
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        select(&source, &FnFilter::all())
    }

    fn paths(targets: &[Target]) -> Vec<&str> {
        targets.iter().map(|t| t.path.as_str()).collect()
    }

    fn reasons(target: &Target) -> Vec<String> {
        match &target.eligibility {
            Eligibility::Eligible => Vec::new(),
            Eligibility::Skipped(reasons) => reasons.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn selects_pub_free_and_associated_functions() {
        let found = targets(
            "pub fn free() {}
             fn private() {}
             pub(crate) fn crate_only() {}
             pub struct Point { pub x: i32 }
             impl Point {
                 pub fn new(x: i32) -> Self { Point { x } }
                 pub fn get(&self) -> i32 { self.x }
                 pub fn by_value(self) -> i32 { self.x }
                 fn helper() {}
             }
             impl Default for Point { fn default() -> Self { Point { x: 0 } } }
             pub trait Shape { fn area() -> f64; }
             pub mod geo { pub fn inner() {} }",
        );
        assert_eq!(
            paths(&found),
            ["crate::free", "crate::Point::new", "crate::geo::inner"]
        );
        assert_eq!(found[0].kind, TargetKind::Free);
        assert_eq!(
            found[1].kind,
            TargetKind::Associated {
                self_ty: "Point".to_owned()
            }
        );
        assert!(
            found.iter().all(|t| t.eligibility.is_eligible()),
            "{found:#?}"
        );
        assert_eq!(found[1].line, 6);
        assert_eq!(found[1].file, PathBuf::from("src/lib.rs"));
    }

    #[test]
    fn skips_test_code() {
        let found = targets(
            "pub fn real() {}
             #[cfg(test)] pub fn only_in_tests() {}
             #[test] pub fn a_test() {}
             #[cfg(test)] mod tests { pub fn helper() {} }
             #[cfg(test)] impl Fake { pub fn make() {} }
             pub struct Fake;",
        );
        assert_eq!(paths(&found), ["crate::real"]);
    }

    #[test]
    fn associated_functions_are_named_after_their_type() {
        let source = CrateSource::from_files([
            (
                "src/lib.rs",
                "mod shapes; pub use shapes::Circle; mod impls;",
            ),
            ("src/shapes.rs", "pub struct Circle { pub r: f64 }"),
            (
                "src/impls.rs",
                "use crate::Circle; impl Circle { pub fn unit() -> Circle { Circle { r: 1.0 } } }",
            ),
        ])
        .unwrap();
        let found = select(&source, &FnFilter::all());
        assert_eq!(paths(&found), ["crate::shapes::Circle::unit"]);
        assert_eq!(found[0].public_path.as_deref(), Some("crate::Circle::unit"));
        assert_eq!(found[0].file, PathBuf::from("src/impls.rs"));
        assert!(found[0].eligibility.is_eligible());
    }

    #[test]
    fn unreachable_functions_are_selected_but_skipped() {
        let found = targets(
            "mod private { pub fn hidden() {} pub fn shown() {} }
             pub use private::shown;
             struct Internal;
             impl Internal { pub fn make() {} }",
        );
        assert_eq!(
            paths(&found),
            [
                "crate::Internal::make",
                "crate::private::hidden",
                "crate::private::shown"
            ]
        );
        assert_eq!(
            reasons(&found[0]),
            ["it is not reachable from outside the crate"]
        );
        assert_eq!(
            reasons(&found[1]),
            ["it is not reachable from outside the crate"]
        );
        assert_eq!(found[1].public_path, None);
        assert_eq!(found[2].public_path.as_deref(), Some("crate::shown"));
        assert!(found[2].eligibility.is_eligible());
    }

    #[test]
    fn signature_problems_are_all_reported() {
        let found = targets(
            "pub async fn fetch() {}
             pub unsafe fn raw() {}
             pub fn generic<T: Clone>(t: T) -> T { t }
             pub fn with_const<const N: usize>() {}
             pub fn lifetimes<'a>(s: &'a str) -> &'a str { s }
             pub fn sort(v: &mut Vec<u8>) {}
             pub fn several(f: impl Fn(), (a, b): (u8, u8)) -> Box<u8> { todo!() }
             pub struct Wrapper<T>(pub T);
             impl<T> Wrapper<T> { pub fn wrap(t: T) -> Self { Wrapper(t) } }",
        );
        let by_path = |path: &str| reasons(found.iter().find(|t| t.path == path).unwrap());
        assert_eq!(by_path("crate::fetch"), ["it is `async`"]);
        assert_eq!(by_path("crate::raw"), ["it is `unsafe`"]);
        assert_eq!(
            by_path("crate::generic")[0],
            "it has type or const parameters"
        );
        assert_eq!(
            by_path("crate::with_const"),
            ["it has type or const parameters"]
        );
        assert!(by_path("crate::lifetimes").is_empty());
        assert_eq!(
            by_path("crate::sort"),
            ["argument `v`: `&mut Vec<u8>` is a mutable reference"]
        );
        assert_eq!(
            by_path("crate::several"),
            [
                "argument `f`: `impl Fn()` is an `impl Trait` type",
                "return type: `Box<u8>` is not a supported type",
            ]
        );
        assert_eq!(
            by_path("crate::Wrapper::wrap")[0],
            "it has type or const parameters"
        );
    }

    #[test]
    fn self_means_the_impl_type() {
        let found = targets(
            "pub struct Open { pub a: u8 }
             impl Open { pub fn new() -> Self { Open { a: 0 } } }
             pub struct Closed { a: u8 }
             impl Closed { pub fn new() -> Self { Closed { a: 0 } } }",
        );
        assert!(found[0].eligibility.is_eligible());
        assert_eq!(
            reasons(&found[1]),
            [
                "return type: `Closed` has a private field `a` and does not derive Serialize and Deserialize"
            ]
        );
    }

    #[test]
    fn globs_match_declared_paths() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub fn a() {} pub mod internal { pub fn b() {} } pub mod api { pub fn c() {} pub fn d() {} }",
        )])
        .unwrap();
        let filter =
            FnFilter::new(&["crate::**"], &["crate::internal::**", "crate::api::d"]).unwrap();
        assert_eq!(
            paths(&select(&source, &filter)),
            ["crate::a", "crate::api::c"]
        );
        let filter = FnFilter::new::<&str>(&["crate::api::*"], &[]).unwrap();
        assert_eq!(
            paths(&select(&source, &filter)),
            ["crate::api::c", "crate::api::d"]
        );
    }
}
