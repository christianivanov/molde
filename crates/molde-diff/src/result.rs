//! What the harness observed: `diff.json` (SPEC.md §5.4).

use serde::{Deserialize, Serialize};

/// The `diff.json` schema version.
pub const DIFF_SCHEMA_VERSION: u32 = 1;

/// The contents of `diff.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffReport {
    pub schema_version: u32,
    /// Cases per (function, rebuild) pair.
    pub cases_per_fn: u32,
    /// The deadline of one call.
    pub timeout_ms: u64,
    pub targets: Vec<TargetDiff>,
}

/// One target function: why it was skipped, or how each rebuild compared with the original.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetDiff {
    /// Its path, with the original names (`crate::stats::median`).
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<PairResult>,
}

/// One (function, rebuild) pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairResult {
    /// The rebuild's id, such as `r00`.
    pub rebuild: String,
    /// The seed of the pair's input generator.
    pub seed: u64,
    #[serde(flatten)]
    pub run: PairRun,
}

/// What the harness reported for a pair, as it prints it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairRun {
    /// Cases run, the last one included.
    pub cases: u32,
    /// Calls that did not return before their deadline.
    pub hung: u32,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Every case gave the same observation on both sides.
    Agree,
    /// A case where they differ: its input (`Debug`) and what each side did.
    Diverge {
        input: String,
        original: Observation,
        rebuilt: Observation,
    },
    /// The harness process died during a call: which side, on which input, and how it ended.
    Crash {
        side: Side,
        input: String,
        detail: String,
    },
    /// The pair could not be run to the end.
    Aborted { reason: String },
}

impl Outcome {
    /// Whether the rebuild behaved differently from the original somewhere.
    pub fn diverged(&self) -> bool {
        matches!(self, Outcome::Diverge { .. } | Outcome::Crash { .. })
    }
}

/// What one call did (SPEC.md §5.4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observation {
    /// It returned this value, in canonical text.
    Value(String),
    /// It panicked, with this message when the payload was a string.
    Panic(Option<String>),
    /// It did not return before the deadline.
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Orig,
    Rebuild,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_harness_output_parses() {
        let agree: PairRun =
            serde_json::from_str(r#"{"cases":2000,"hung":0,"outcome":"agree"}"#).unwrap();
        assert_eq!(agree.outcome, Outcome::Agree);
        assert_eq!(agree.cases, 2000);
        let diverge: PairRun = serde_json::from_str(
            r#"{"cases":3,"hung":1,"outcome":"diverge","input":"(\"é\",)","original":{"value":"\"\""},"rebuilt":"timeout"}"#,
        )
        .unwrap();
        assert_eq!(
            diverge.outcome,
            Outcome::Diverge {
                input: "(\"é\",)".into(),
                original: Observation::Value("\"\"".into()),
                rebuilt: Observation::Timeout
            }
        );
        assert!(diverge.outcome.diverged());
        let panic: Observation = serde_json::from_str(r#"{"panic":null}"#).unwrap();
        assert_eq!(panic, Observation::Panic(None));
        let pair = PairResult {
            rebuild: "r00".into(),
            seed: 7,
            run: agree,
        };
        assert_eq!(
            serde_json::to_string(&pair).unwrap(),
            r#"{"rebuild":"r00","seed":7,"cases":2000,"hung":0,"outcome":"agree"}"#
        );
    }
}
