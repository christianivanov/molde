//! `extract.json`: what extraction selected, changed and split (SPEC.md §5.1, output).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::blank::{BlankReason, FnAction, FnChange};
use crate::obfuscate::RenameMap;
use crate::output::BlankCrate;
use crate::select::{Eligibility, Target, TargetKind};
use crate::signature::{FnSignature, UserType};
use crate::split::TestCase;

/// The `extract.json` file name, in the run directory.
pub const EXTRACT_FILE: &str = "extract.json";
/// The `extract.json` schema version.
pub const EXTRACT_SCHEMA_VERSION: u32 = 1;

/// The contents of `extract.json`. Paths and ids use the original names; `renames` maps them
/// to the names in the blank crate when it was obfuscated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractReport {
    pub schema_version: u32,
    pub targets: Vec<TargetEntry>,
    /// The crate's types that the targets' signatures use, by public path. Absent from runs
    /// extracted before T3.3.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<UserType>,
    pub changes: Vec<ChangeEntry>,
    pub tests: Vec<TestCase>,
    /// Doctests that could not become tests, by id.
    pub unconverted_doctests: Vec<String>,
    pub renames: Option<RenameMap>,
}

/// A selected function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetEntry {
    pub path: String,
    pub public_path: Option<String>,
    /// For an associated function, its impl's self type.
    pub self_ty: Option<String>,
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
    /// Why the harness cannot exercise it; empty when it can.
    pub skipped: Vec<String>,
    /// Its types, for the harness: present when it is eligible and they could be modeled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<FnSignature>,
    /// Why an eligible target's types could not be modeled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_error: Option<String>,
}

impl TargetEntry {
    pub fn eligible(&self) -> bool {
        self.skipped.is_empty()
    }
}

/// What blanking did to one function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEntry {
    pub path: String,
    pub file: PathBuf,
    pub line: usize,
    pub action: ChangeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    BlankedTarget,
    BlankedTraitImpl,
    BlankedTraitDefault,
    BlankedUsedByTests,
    Deleted,
    KeptImplTrait,
    KeptConstEval,
}

impl ExtractReport {
    pub fn new(blank: &BlankCrate) -> Self {
        Self {
            schema_version: EXTRACT_SCHEMA_VERSION,
            targets: blank.targets.iter().map(TargetEntry::from).collect(),
            types: blank.types.clone(),
            changes: blank.changes.iter().map(ChangeEntry::from).collect(),
            tests: blank.tests.clone(),
            unconverted_doctests: blank.unconverted_doctests.clone(),
            renames: blank.renames.clone(),
        }
    }
}

impl From<&Target> for TargetEntry {
    fn from(target: &Target) -> Self {
        Self {
            path: target.path.clone(),
            public_path: target.public_path.clone(),
            self_ty: match &target.kind {
                TargetKind::Free => None,
                TargetKind::Associated { self_ty } => Some(self_ty.clone()),
            },
            file: target.file.clone(),
            line: target.line,
            column: target.column,
            skipped: match &target.eligibility {
                Eligibility::Eligible => Vec::new(),
                Eligibility::Skipped(reasons) => reasons.iter().map(ToString::to_string).collect(),
            },
            signature: target.signature.clone().and_then(Result::ok),
            signature_error: target.signature.clone().and_then(Result::err),
        }
    }
}

impl From<&FnChange> for ChangeEntry {
    fn from(change: &FnChange) -> Self {
        Self {
            path: change.path.clone(),
            file: change.file.clone(),
            line: change.line,
            action: match change.action {
                FnAction::Blanked(BlankReason::Target) => ChangeAction::BlankedTarget,
                FnAction::Blanked(BlankReason::TraitImpl) => ChangeAction::BlankedTraitImpl,
                FnAction::Blanked(BlankReason::TraitDefault) => ChangeAction::BlankedTraitDefault,
                FnAction::Blanked(BlankReason::UsedByTests) => ChangeAction::BlankedUsedByTests,
                FnAction::Deleted => ChangeAction::Deleted,
                FnAction::KeptImplTrait => ChangeAction::KeptImplTrait,
                FnAction::KeptConstEval => ChangeAction::KeptConstEval,
            },
        }
    }
}
