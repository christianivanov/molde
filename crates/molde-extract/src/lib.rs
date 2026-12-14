//! Builds the blank crate: selects target functions, blanks bodies, splits tests, obfuscates (SPEC.md §5.1).
//!
//! So far: loading a target crate ([`CrateSource`]), selecting its target functions with their
//! eligibility ([`select`]), and writing the blank crate ([`blank_crate`]).

use std::path::PathBuf;

mod attrs;
mod blank;
mod eligibility;
mod glob;
mod index;
mod output;
mod rewrite;
mod select;
mod source;

pub use blank::{BlankReason, FnAction, FnChange};
pub use eligibility::{ProblemKind, TypeProblem};
pub use glob::{FnFilter, PathGlob};
pub use output::{BlankCrate, BlankOptions, blank_crate};
pub use select::{Eligibility, Site, SkipReason, Target, TargetKind, select};
pub use source::{CrateSource, ModuleSource};

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("cannot read {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}: {message}", path.display())]
    Manifest { path: PathBuf, message: String },
    #[error("{} does not exist", path.display())]
    MissingFile { path: PathBuf },
    #[error("{}:{line}:{column}: {source}", path.display())]
    Parse {
        path: PathBuf,
        line: usize,
        column: usize,
        #[source]
        source: syn::Error,
    },
    #[error(
        "module `{module}` (declared in {}) has no file: looked for {}",
        declared_in.display(),
        candidates.iter().map(|c| c.display().to_string()).collect::<Vec<_>>().join(" and ")
    )]
    MissingModule {
        module: String,
        declared_in: PathBuf,
        candidates: Vec<PathBuf>,
    },
    #[error("{} exists and is not empty", path.display())]
    OutputNotEmpty { path: PathBuf },
    #[error("invalid glob `{glob}`: {reason}")]
    InvalidGlob { glob: String, reason: String },
}
