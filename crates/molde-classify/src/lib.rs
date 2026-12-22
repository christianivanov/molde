//! Clusters divergences into gaps and classifies them: surprise, ambiguity, isolated, overfit (SPEC.md §5.5).
//!
//! First, overfit detection. A successful rebuild overfits a target function when it
//! fails a hidden test of that function ([`assemble`] and [`hidden_results`]), or when its source
//! compares the function's inputs against literals of the visible tests ([`find_hardcoding`]).
//! [`OverfitReport`] holds both per rebuild, and which targets they make overfit: those leave the
//! tightness index.
//!
//! Then the gaps: [`classify`] takes what every rebuild does on each divergent input, decides
//! whether it is a surprise, an ambiguity or isolated ([`GapKind`]), and clusters the inputs
//! into [`Gap`]s.
//!
//! The hidden tests run in an offline execution sandbox, never in a rebuild sandbox: no agent
//! ever shares a workspace with them (ADR-003).

mod gaps;
mod hardcode;
mod hidden;
mod literal;
mod overfit;
mod shape;

use std::fs;
use std::path::{Path, PathBuf};

pub use gaps::{
    Behavior, Function, FunctionGaps, GAPS_SCHEMA_VERSION, Gap, GapKind, GapsReport, SetAside,
    classify,
};
pub use hardcode::{
    HardcodedLiteral, Hardcoding, MIN_HARDCODED_LITERALS, TargetRef, find_hardcoding,
};
pub use hidden::{
    Binary, Expected, HiddenOutcome, LineOutcome, TestLine, assemble, crate_lib_name, expected,
    hidden_results, lib_root, parse_test_output, with_test_file,
};
pub use literal::{LitValue, TestLiterals, visible_test_literals};
pub use overfit::{
    HiddenCheck, HiddenResult, OVERFIT_SCHEMA_VERSION, OverfitReport, RebuildOverfit,
    rebuild_targets, tested_functions,
};
pub use shape::{Feature, features};

#[derive(Debug, thiserror::Error)]
pub enum ClassifyError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}:{line}:{column}: {source}", path.display())]
    Parse {
        path: PathBuf,
        line: usize,
        column: usize,
        #[source]
        source: syn::Error,
    },
    #[error("{}: {message}", path.display())]
    Manifest { path: PathBuf, message: String },
    #[error("cannot put hidden test {id} into {}: {message}", file.display())]
    Insert {
        id: String,
        file: PathBuf,
        message: String,
    },
}

fn read(path: &Path) -> Result<String, ClassifyError> {
    fs::read_to_string(path).map_err(|source| ClassifyError::Read {
        path: path.to_path_buf(),
        source,
    })
}

fn write(path: &Path, text: &str) -> Result<(), ClassifyError> {
    let err = |source| ClassifyError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    fs::write(path, text).map_err(err)
}

/// Parses `rel`, a file of the crate in `root`.
fn parse(root: &Path, rel: &Path) -> Result<syn::File, ClassifyError> {
    syn::parse_file(&read(&root.join(rel))?).map_err(|source| {
        let start = source.span().start();
        ClassifyError::Parse {
            path: rel.to_path_buf(),
            line: start.line,
            column: start.column + 1,
            source,
        }
    })
}

/// The `.rs` files under `root/dir`, relative to `root`, in name order. None if it is missing.
fn rust_files(root: &Path, dir: &Path) -> Result<Vec<PathBuf>, ClassifyError> {
    let mut out = Vec::new();
    if root.join(dir).is_dir() {
        walk(root, dir, &mut out)?;
    }
    out.retain(|p| p.extension().is_some_and(|e| e == "rs"));
    Ok(out)
}

fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), ClassifyError> {
    let dir = root.join(rel);
    let err = |source| ClassifyError::Read {
        path: dir.clone(),
        source,
    };
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(&dir)
        .map_err(err)?
        .collect::<Result<_, _>>()
        .map_err(err)?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let inner = rel.join(entry.file_name());
        let kind = entry.file_type().map_err(err)?;
        if kind.is_dir() {
            walk(root, &inner, out)?;
        } else if kind.is_file() {
            out.push(inner);
        }
    }
    Ok(())
}

/// Whether an item is test code: `#[test]`, `#[cfg(test)]`, or one of the test attributes the
/// test split knows.
fn is_test_item(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let path = attr.path();
        let last = path.segments.last().map(|s| s.ident.to_string());
        matches!(
            last.as_deref(),
            Some("test" | "test_case" | "rstest" | "quickcheck")
        ) || (path.is_ident("cfg") && attr.parse_args::<syn::Ident>().is_ok_and(|i| i == "test"))
    })
}

/// The attributes of an item, for the kinds that can be test code.
fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    use syn::Item;
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}
