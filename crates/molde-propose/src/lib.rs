//! Turns gaps into candidate tests and keeps only those that pass the kill-check (SPEC.md §5.6).
//!
//! [`drafts`] writes a regression test for each gap: the function on the gap's input does what
//! the original does. The kill-check, which `molde propose` runs in the execution sandbox, then
//! accepts a test only if it passes on the original and fails on at least one of the rebuilds
//! that make the gap ([`judge`]).

mod draft;
mod value;

use molde_classify::GapKind;
use serde::{Deserialize, Serialize};

pub use draft::{Draft, Test, TestFile, drafts, test_file};
pub use value::Names;

/// The `proposals.json` schema version.
pub const PROPOSALS_SCHEMA_VERSION: u32 = 1;

/// The integration test the proposals are for, in the target crate.
pub const TEST_FILE: &str = "tests/molde_gaps.rs";

/// The contents of `proposals.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalsReport {
    pub schema_version: u32,
    /// One entry per gap, in the order of `gaps.json`.
    pub proposals: Vec<Proposal>,
}

impl ProposalsReport {
    pub fn accepted(&self) -> usize {
        self.proposals
            .iter()
            .filter(|p| matches!(p.verdict, Verdict::Accepted { .. }))
            .count()
    }
}

/// A test for a gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// The gap's id in `gaps.json`.
    pub gap: String,
    pub kind: GapKind,
    /// The function's path, with the original names.
    pub function: String,
    /// The name of the test.
    pub name: String,
    /// Its code, for [`TEST_FILE`]. Absent when it could not be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    #[serde(flatten)]
    pub verdict: Verdict,
}

/// What the kill-check concluded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// It passes on the original and fails on these rebuilds, some of them the gap's.
    Accepted {
        kills: Vec<String>,
    },
    Rejected {
        reason: String,
    },
}

/// How a test went against a crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    Passed,
    /// It failed, or killed its process.
    Failed,
    /// It did not end in time.
    Hung,
    /// Nothing can be said: it did not compile there, or was not found in the output.
    Unknown,
}

/// The verdict on a test of a gap where `divergent` rebuilds differ from the original:
/// `original` is how it went there, `rebuilds` on each rebuild.
pub fn judge(original: Ran, rebuilds: &[(String, Ran)], divergent: &[String]) -> Verdict {
    let rejected = |reason: &str| Verdict::Rejected {
        reason: reason.to_owned(),
    };
    match original {
        Ran::Passed => {}
        Ran::Failed => return rejected("it fails on the original"),
        Ran::Hung => return rejected("it hangs on the original"),
        Ran::Unknown => return rejected("it did not run on the original"),
    }
    let kills: Vec<String> = rebuilds
        .iter()
        .filter(|(_, ran)| matches!(ran, Ran::Failed | Ran::Hung))
        .map(|(id, _)| id.clone())
        .collect();
    let unknown: Vec<&str> = rebuilds
        .iter()
        .filter(|(id, ran)| *ran == Ran::Unknown && divergent.contains(id))
        .map(|(id, _)| id.as_str())
        .collect();
    if kills.iter().any(|id| divergent.contains(id)) {
        Verdict::Accepted { kills }
    } else if !unknown.is_empty() {
        rejected(&format!(
            "it does not compile or gives no result on {}, and passes on the gap's other rebuilds",
            unknown.join(", ")
        ))
    } else {
        // Such as `-0.0` and `0.0`, which are equal.
        rejected("it passes on every rebuild of the gap: `==` does not see the difference")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_must_pass_on_the_original_and_kill_a_rebuild_of_the_gap() {
        let rebuilds = |a, b| [("r00".to_owned(), a), ("r01".to_owned(), b)];
        let gap = ["r01".to_owned()];
        assert_eq!(
            judge(Ran::Passed, &rebuilds(Ran::Failed, Ran::Failed), &gap),
            Verdict::Accepted {
                kills: vec!["r00".into(), "r01".into()]
            }
        );
        assert!(matches!(
            judge(Ran::Passed, &rebuilds(Ran::Passed, Ran::Hung), &gap),
            Verdict::Accepted { .. }
        ));
        for (original, rebuilds) in [
            (Ran::Failed, rebuilds(Ran::Failed, Ran::Failed)),
            (Ran::Hung, rebuilds(Ran::Failed, Ran::Failed)),
            (Ran::Unknown, rebuilds(Ran::Failed, Ran::Failed)),
            // Kills one, but not one that makes the gap; or it could not run there.
            (Ran::Passed, rebuilds(Ran::Failed, Ran::Passed)),
            (Ran::Passed, rebuilds(Ran::Passed, Ran::Unknown)),
        ] {
            assert!(matches!(
                judge(original, &rebuilds, &gap),
                Verdict::Rejected { .. }
            ));
        }
    }
}
