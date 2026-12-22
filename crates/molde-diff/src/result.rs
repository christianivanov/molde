//! What the harness observed: `diff.json` (SPEC.md §5.4).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::codegen::Normalize;

/// The `diff.json` schema version. 2: divergences are shrunk, several per pair, and listed in
/// `divergences.jsonl`; `diff.json` counts them. 3: each divergence has its input's `replay`
/// form, and `evaluations.jsonl` holds what every rebuild does on it. 4: each pair counts its
/// `diverging` cases, over its whole budget.
pub const DIFF_SCHEMA_VERSION: u32 = 4;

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
    /// How its results were compared, when not by default (`[diff.normalize]`).
    #[serde(default, skip_serializing_if = "Normalize::is_default")]
    pub normalize: Normalize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<PairResult>,
}

/// One (function, rebuild) pair in `diff.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairResult {
    /// The rebuild's id, such as `r00`.
    pub rebuild: String,
    /// The seed of the pair's input generator.
    pub seed: u64,
    /// Cases run, shrinking steps left out.
    pub cases: u32,
    /// Those of them on which the rebuild differed from the original.
    pub diverging: u32,
    /// Calls that did not return before their deadline.
    pub hung: u32,
    /// Distinct minimal divergences found, listed in `divergences.jsonl`.
    pub divergences: usize,
    #[serde(flatten)]
    pub end: End,
}

impl PairResult {
    pub fn new(rebuild: String, seed: u64, run: &PairRun) -> Self {
        Self {
            rebuild,
            seed,
            cases: run.cases,
            diverging: run.diverging,
            hung: run.hung,
            divergences: run.divergences.len(),
            end: run.end.clone(),
        }
    }

    /// Whether the rebuild behaved differently from the original somewhere.
    pub fn diverged(&self) -> bool {
        self.divergences > 0
    }

    /// The share of its cases on which the rebuild differed from the original. `None` if no
    /// case ran.
    pub fn divergence_rate(&self) -> Option<f64> {
        (self.cases > 0).then(|| f64::from(self.diverging) / f64::from(self.cases))
    }
}

/// What the harness found for a pair.
#[derive(Debug, Clone, PartialEq)]
pub struct PairRun {
    /// Cases run, shrinking steps left out.
    pub cases: u32,
    /// Those of them on which the rebuild differed from the original.
    pub diverging: u32,
    /// Calls that did not return before their deadline.
    pub hung: u32,
    /// Distinct minimal divergences, in the order found.
    pub divergences: Vec<Divergence>,
    pub end: End,
}

impl PairRun {
    /// Whether the rebuild behaved differently from the original somewhere.
    pub fn diverged(&self) -> bool {
        !self.divergences.is_empty()
    }
}

/// An input on which the rebuild did not do what the original did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Divergence {
    /// The input, as `Debug` text: a tuple of the arguments.
    pub input: String,
    /// The input as JSON: `null` for `()` and `None`, `{"Ok": v}`, arrays for tuples, arrays
    /// of `[key, value]` pairs for maps, and `"NaN"`, `"inf"`, `"-inf"` for those floats.
    pub input_json: serde_json::Value,
    /// The input as the harness saves it, without loss, to run it again ([`crate::evaluate`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub replay: String,
    pub original: Observation,
    pub rebuilt: Observation,
    /// Whether proptest shrank the input to a minimal one. A divergence where a call timed
    /// out or the process died is recorded as found.
    pub shrunk: bool,
}

/// How a pair's run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "snake_case")]
pub enum End {
    /// It ran to the end: the cases were spent, or a call hung where the other side did not.
    Completed,
    /// The harness process died during a call: which side, on which input, and how it ended.
    /// When the rebuild's call killed it, that is also the pair's last divergence.
    Crash {
        side: Side,
        input: String,
        detail: String,
    },
    /// The pair could not be run to the end.
    Aborted { reason: String },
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
    /// It killed the process (a stack overflow, an abort): the end of its stderr.
    Crash(String),
}

/// In a few words: `returns 3`, `panics`.
impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(v) => write!(f, "returns {v}"),
            Self::Panic(_) => f.write_str("panics"),
            Self::Timeout => f.write_str("hangs"),
            Self::Crash(_) => f.write_str("crashes"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Orig,
    Rebuild,
}

/// One line of `divergences.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DivergenceRecord {
    /// The function's path, with the original names.
    pub function: String,
    pub rebuild: String,
    /// The pair's seed: running the pair again with it finds the same divergences.
    pub seed: u64,
    #[serde(flatten)]
    pub divergence: Divergence,
}

/// What the original and every rebuild do on one divergent input: a line of
/// `evaluations.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluationRecord {
    /// The function's path, with the original names.
    pub function: String,
    /// The input, as in [`Divergence`].
    pub input: String,
    pub input_json: serde_json::Value,
    pub replay: String,
    pub shrunk: bool,
    /// The rebuilds whose comparison with the original found this input.
    pub found_by: Vec<String>,
    /// One entry per side: the original, then every rebuild. Shorter when `error` is set.
    pub outcomes: Vec<Outcome>,
    /// Why some sides could not be evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What one side did on an evaluated input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// `orig`, or a rebuild's id.
    pub side: String,
    pub did: Observation,
    /// Sides with the same number did the same, under the function's normalizers.
    pub group: usize,
}

/// The lines the harness prints: each divergence as it is found, then a summary.
#[derive(Debug, Deserialize)]
pub(crate) struct DivergenceLine {
    pub divergence: Divergence,
}

/// The lines an evaluation prints: what a side did on an input, or how that input ended.
#[derive(Debug, Deserialize)]
pub(crate) struct EvaluationLine {
    /// The input's index.
    pub input: usize,
    pub outcome: Option<Outcome>,
    pub end: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SummaryLine {
    pub cases: u32,
    pub diverging: u32,
    pub hung: u32,
    #[serde(flatten)]
    pub end: End,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_harness_output_parses() {
        let line: DivergenceLine = serde_json::from_str(
            r#"{"divergence":{"input":"(\"é\",)","input_json":["é"],"replay":"1 233","original":{"value":"\"\""},"rebuilt":"timeout","shrunk":false}}"#,
        )
        .unwrap();
        assert_eq!(
            line.divergence,
            Divergence {
                input: "(\"é\",)".into(),
                input_json: serde_json::json!(["é"]),
                replay: "1 233".into(),
                original: Observation::Value("\"\"".into()),
                rebuilt: Observation::Timeout,
                shrunk: false,
            }
        );
        let done: SummaryLine =
            serde_json::from_str(r#"{"cases":2000,"diverging":4,"hung":0,"end":"completed"}"#)
                .unwrap();
        assert_eq!(
            (done.cases, done.diverging, done.end),
            (2000, 4, End::Completed)
        );
        let aborted: SummaryLine = serde_json::from_str(
            r#"{"cases":3,"diverging":0,"hung":5,"end":"aborted","reason":"more than 4 calls did not return"}"#,
        )
        .unwrap();
        assert!(matches!(aborted.end, End::Aborted { .. }));
        let panic: Observation = serde_json::from_str(r#"{"panic":null}"#).unwrap();
        assert_eq!(panic, Observation::Panic(None));
    }

    #[test]
    fn diff_json_counts_and_jsonl_lists() {
        let divergence = Divergence {
            input: "(-1,)".into(),
            input_json: serde_json::json!([-1]),
            replay: "-1".into(),
            original: Observation::Value("0".into()),
            rebuilt: Observation::Crash("SIGABRT".into()),
            shrunk: true,
        };
        let run = PairRun {
            cases: 12,
            diverging: 3,
            hung: 0,
            divergences: vec![divergence.clone()],
            end: End::Completed,
        };
        let pair = PairResult::new("r00".into(), 7, &run);
        assert!(pair.diverged() && run.diverged());
        assert_eq!(pair.divergence_rate(), Some(0.25));
        assert_eq!(
            serde_json::to_string(&pair).unwrap(),
            r#"{"rebuild":"r00","seed":7,"cases":12,"diverging":3,"hung":0,"divergences":1,"end":"completed"}"#
        );
        let record = DivergenceRecord {
            function: "crate::half".into(),
            rebuild: "r00".into(),
            seed: 7,
            divergence,
        };
        let line = serde_json::to_string(&record).unwrap();
        assert_eq!(
            line,
            r#"{"function":"crate::half","rebuild":"r00","seed":7,"input":"(-1,)","input_json":[-1],"replay":"-1","original":{"value":"0"},"rebuilt":{"crash":"SIGABRT"},"shrunk":true}"#
        );
        assert_eq!(
            serde_json::from_str::<DivergenceRecord>(&line).unwrap(),
            record
        );
    }
}
