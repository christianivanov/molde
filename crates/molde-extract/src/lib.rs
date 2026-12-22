//! Builds the blank crate: selects target functions, blanks bodies, splits tests, obfuscates (SPEC.md §5.1).
//!
//! Loads a target crate ([`CrateSource`]), selects its target functions with their eligibility
//! ([`select`]), and writes the blank crate and the hidden tests ([`blank_crate`]), obfuscated on
//! request ([`RenameMap`]).

use std::path::PathBuf;

mod attrs;
mod blank;
mod dictionary;
mod doctest;
mod eligibility;
mod glob;
mod index;
mod mutate;
mod obfuscate;
mod output;
mod report;
mod rewrite;
mod select;
mod signature;
mod size;
mod source;
mod split;

pub use blank::{BlankReason, FnAction, FnChange};
pub use dictionary::{DICTIONARY_LIMIT, Dictionary, dictionary, dictionary_of};
pub use eligibility::{ProblemKind, TypeProblem};
pub use glob::{FnFilter, PathGlob};
pub use mutate::{
    MUTANTS_MODULE, Mutant, MutantPlan, MutationTarget, Operator, mutant_at, mutants,
};
pub use obfuscate::{NEW_CRATE_NAME, RenameMap};
pub use output::{
    BlankCrate, BlankOptions, HIDDEN_MANIFEST, blank_crate, doctests_as_tests, original_crate,
};
pub use report::{
    ChangeAction, ChangeEntry, EXTRACT_FILE, EXTRACT_SCHEMA_VERSION, ExtractReport, TargetEntry,
};
pub use select::{Eligibility, Site, SkipReason, Target, TargetKind, select};
pub use signature::{Field, Fields, FnSignature, Param, Shape, Ty, UserType, Variant, user_types};
pub use source::{CrateSource, ModuleSource};
pub use split::{HIDDEN_SCHEMA_VERSION, HiddenManifest, HiddenTest, TestCase, TestGroup};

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
