//! What the self-calibration found: `calibration.json` (SPEC.md §5.4, ADR-001).
//!
//! Two checks per function. **Identity**: the original against a verbatim copy of itself must
//! never diverge; if it does, the function is nondeterministic (hash order, time, randomness)
//! and no divergence of it can be trusted. **Sensitivity**: the original against mutants of
//! itself (`molde_extract::mutants`) must catch at least `min_kill_rate` of them; if it does
//! not, the generator is too weak for the function, and its silence proves nothing.

use molde_extract::{Mutant, Operator};
use serde::{Deserialize, Serialize};

use crate::result::End;

/// The `calibration.json` schema version.
pub const CALIBRATION_SCHEMA_VERSION: u32 = 1;

/// The contents of `calibration.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub schema_version: u32,
    /// Cases per pair, identity and mutants alike.
    pub cases_per_fn: u32,
    pub timeout_ms: u64,
    pub mutants_per_fn: u32,
    pub min_kill_rate: f64,
    pub targets: Vec<TargetCalibration>,
}

impl CalibrationReport {
    /// Whether every exercised function passed both checks. Functions without mutants pass:
    /// their sensitivity is unknown, which the report says.
    pub fn passed(&self) -> bool {
        self.targets.iter().all(|t| t.verdict.passed())
    }
}

/// One target function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetCalibration {
    /// Its path, with the original names.
    pub path: String,
    pub verdict: Verdict,
    /// The original against a copy of itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<CheckRun>,
    /// Each mutant, and whether the harness caught it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutants: Vec<MutantRun>,
    /// Mutants made but left out because they did not compile.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl TargetCalibration {
    /// The share of its mutants caught, when it has any that ran.
    pub fn kill_rate(&self) -> Option<f64> {
        let ran: Vec<&MutantRun> = self.mutants.iter().filter(|m| m.killed.is_some()).collect();
        if ran.is_empty() {
            return None;
        }
        let killed = ran.iter().filter(|m| m.killed == Some(true)).count();
        Some(killed as f64 / ran.len() as f64)
    }
}

/// What the calibration concluded about a function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Not exercised by the harness.
    Skipped { reason: String },
    /// The original and its copy diverged: the function does not always do the same thing.
    Nondeterministic,
    /// Too few mutants were caught: the generator is too weak for this function.
    Weak { kill_rate: f64 },
    /// No mutant could be made (nothing to mutate, or a `const fn`): sensitivity unknown.
    Unmeasured,
    /// Both checks passed.
    Calibrated { kill_rate: f64 },
}

impl Verdict {
    pub fn passed(&self) -> bool {
        !matches!(self, Verdict::Nondeterministic | Verdict::Weak { .. })
    }
}

/// A pair of the calibration, in short.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckRun {
    pub seed: u64,
    pub cases: u32,
    /// Distinct minimal divergences (the identity) or 0 and 1 (a mutant stops at the first).
    pub divergences: usize,
    /// The first divergence's input, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(flatten)]
    pub end: End,
}

/// One mutant and its pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MutantRun {
    pub id: u32,
    pub operator: Operator,
    pub line: usize,
    pub change: String,
    /// Caught (a divergence), survived, or `None` when its pair did not run to the end.
    pub killed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<CheckRun>,
}

impl MutantRun {
    pub fn new(mutant: &Mutant) -> Self {
        Self {
            id: mutant.id,
            operator: mutant.operator,
            line: mutant.line,
            change: mutant.change.clone(),
            killed: None,
            run: None,
        }
    }
}

/// The verdict for a function from its identity run and its mutants: nondeterministic first,
/// then the kill rate against `min_kill_rate`.
pub fn verdict(identity: &CheckRun, mutants: &[MutantRun], min_kill_rate: f64) -> Verdict {
    if identity.divergences > 0 {
        return Verdict::Nondeterministic;
    }
    let ran: Vec<&MutantRun> = mutants.iter().filter(|m| m.killed.is_some()).collect();
    if ran.is_empty() {
        return Verdict::Unmeasured;
    }
    let killed = ran.iter().filter(|m| m.killed == Some(true)).count();
    let kill_rate = killed as f64 / ran.len() as f64;
    if kill_rate < min_kill_rate {
        Verdict::Weak { kill_rate }
    } else {
        Verdict::Calibrated { kill_rate }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(divergences: usize) -> CheckRun {
        CheckRun {
            seed: 1,
            cases: 10,
            divergences,
            input: None,
            end: End::Completed,
        }
    }

    fn mutant(killed: Option<bool>) -> MutantRun {
        MutantRun {
            id: 1,
            operator: Operator::Boundary,
            line: 3,
            change: "`<` to `<=`".into(),
            killed,
            run: None,
        }
    }

    #[test]
    fn verdicts() {
        let caught = [mutant(Some(true)), mutant(Some(false)), mutant(None)];
        assert_eq!(verdict(&run(1), &caught, 0.5), Verdict::Nondeterministic);
        // The mutant that did not run to the end does not count.
        assert_eq!(
            verdict(&run(0), &caught, 0.5),
            Verdict::Calibrated { kill_rate: 0.5 }
        );
        assert_eq!(
            verdict(&run(0), &caught, 0.6),
            Verdict::Weak { kill_rate: 0.5 }
        );
        assert_eq!(verdict(&run(0), &[mutant(None)], 0.5), Verdict::Unmeasured);
        assert!(!Verdict::Weak { kill_rate: 0.0 }.passed());
        assert!(Verdict::Unmeasured.passed());
        let json = serde_json::to_value(Verdict::Calibrated { kill_rate: 0.75 }).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"verdict": "calibrated", "kill_rate": 0.75})
        );
    }
}
