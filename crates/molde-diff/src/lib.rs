//! Generates and runs the differential harness between the original and each rebuild
//! (SPEC.md §5.4).
//!
//! - [`plan`] decides, from `extract.json`, which target functions the harness exercises and
//!   why the others are skipped.
//! - [`generate`] writes the harness crate: a binary depending on the original and on every
//!   rebuild through Cargo dependency renames, with proptest strategies for each argument.
//! - [`build`] and [`run_pair`] run it in the execution sandbox, one (function, rebuild) pair
//!   per process, and read what it found: the minimal inputs on which the rebuild does not do
//!   what the original does.
//! - [`evaluate`] then runs the original and every rebuild on each of those inputs.
//!
//! Each call runs in a thread of its own with a deadline: a call returns a value, panics, or
//! times out, and the two sides agree when they did the same thing (equal values, compared as
//! canonical text, or structurally under the function's normalizers, [`Normalize`]). Each
//! divergence is shrunk to a minimal input by proptest. The crate's own types are generated as
//! mirrors and built structurally on each side, or through serde (`types`).

mod calibration;
mod codegen;
mod result;
mod run;
mod types;

use std::path::{Path, PathBuf};

use molde_extract::{ExtractReport, RenameMap};
use molde_sandbox::SandboxError;

pub use calibration::{
    CALIBRATION_SCHEMA_VERSION, CalibrationReport, CheckRun, MutantRun, TargetCalibration, Verdict,
    verdict,
};
pub use codegen::{
    HARNESS_NAME, HarnessSpec, HarnessTarget, MUTANT, Normalize, ORIG, PROPTEST_VERSION, SUPPORT,
    Sizes, copy_crate, generate, main_rs, mutant_id, owned, strategy, unsupported,
};
pub use result::{
    DIFF_SCHEMA_VERSION, DiffReport, Divergence, DivergenceRecord, End, EvaluationRecord,
    Observation, Outcome, PairResult, PairRun, Side, TargetDiff,
};
pub use run::{
    BUILD_TIMEOUT, ErrorAt, Evaluation, PROGRESS_FILE, PairArgs, build, build_locating, evaluate,
    evaluation_limit, fetch_dependencies, pair_limit, pair_seed, run_pair,
};
pub use types::MAX_DEPTH;

#[derive(Debug, thiserror::Error)]
pub enum DiffError {
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}: {message}", path.display())]
    Manifest { path: PathBuf, message: String },
    #[error("{} exists and is not empty", .0.display())]
    NotEmpty(PathBuf),
    #[error("the harness does not build:\n{0}")]
    Build(String),
}

pub(crate) fn io(path: &Path, source: std::io::Error) -> DiffError {
    DiffError::Io {
        path: path.to_owned(),
        source,
    }
}

/// What the harness does with one target of `extract.json`.
#[derive(Debug, Clone, PartialEq)]
pub enum Planned {
    Exercised(HarnessTarget),
    Skipped { path: String, reason: String },
}

/// The targets of `report`, in its order: exercised, or skipped with the reason.
pub fn plan(report: &ExtractReport) -> Vec<Planned> {
    report
        .targets
        .iter()
        .map(|target| {
            let skip = |reason: String| Planned::Skipped {
                path: target.path.clone(),
                reason,
            };
            if !target.eligible() {
                return skip(format!("not eligible: {}", target.skipped.join("; ")));
            }
            let (Some(signature), Some(public)) = (&target.signature, &target.public_path) else {
                return skip(target.signature_error.clone().unwrap_or_else(|| {
                    "extract.json has no signature for it (extracted by an older molde)".into()
                }));
            };
            if let Some(reason) = unsupported(signature, &report.types, report.renames.is_some()) {
                return skip(reason);
            }
            Planned::Exercised(HarnessTarget {
                path: target.path.clone(),
                orig_path: public.clone(),
                rebuild_path: rebuild_path(public, report.renames.as_ref()),
                signature: signature.clone(),
                normalize: Normalize::default(),
                mutants: Vec::new(),
            })
        })
        .collect()
}

fn rebuild_path(public: &str, renames: Option<&RenameMap>) -> String {
    renames.map_or_else(|| public.to_owned(), |map| map.path(public))
}
