//! `report.json`: the canonical results of a run (SPEC.md §5.7, §6).

use std::cmp::Ordering;
use std::path::PathBuf;

use molde_classify::{
    FunctionGaps, Gap, GapKind, GapsReport, HiddenCheck, OverfitReport, SetAside,
};
use molde_core::RunManifest;
use molde_core::config::{AgentSpec, Blindness};
use molde_diff::{CalibrationReport, DiffReport, End, Normalize, TargetDiff, Verdict};
use molde_extract::{ExtractReport, TargetEntry};
use molde_propose::{Proposal, ProposalsReport};
use serde::{Deserialize, Serialize};

use crate::metrics::{Interval, mean, weighted_mean, wilson};

/// The `report.json` schema version.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// What the other steps left in the run.
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    pub run: &'a RunManifest,
    pub extract: &'a ExtractReport,
    pub diff: &'a DiffReport,
    pub overfit: &'a OverfitReport,
    pub gaps: &'a GapsReport,
    /// `None` when `molde calibrate` did not run.
    pub calibration: Option<&'a CalibrationReport>,
    /// `None` when `molde propose` did not run since the gaps were found.
    pub proposals: Option<&'a ProposalsReport>,
}

/// The files of the run do not go together.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    #[error("diff.json has no {0}, which extract.json selects")]
    NotCompared(String),
    #[error("gaps.json and diff.json disagree on {0}")]
    NotClassified(String),
}

/// The contents of `report.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub run_id: String,
    pub molde_version: String,
    pub crate_name: String,
    pub git_commit: Option<String>,
    pub setup: Setup,
    /// Successful rebuilds over attempted ones. The same for every function: an agent rebuilds
    /// the whole crate.
    pub rebuild_rate: Option<f64>,
    pub cost: Cost,
    pub calibration: Option<Calibration>,
    pub index: Index,
    /// In the order of `extract.json`.
    pub functions: Vec<FunctionReport>,
    /// A test for each gap, by the gap's id, with the kill-check's verdict. Absent when
    /// `molde propose` did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposals: Option<Vec<Proposal>>,
}

/// What the numbers were measured with, and so what they are about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    pub agents: Vec<AgentSpec>,
    pub blindness: Blindness,
    pub obfuscated: bool,
    /// Rebuilds attempted, and those that compile and pass every visible test.
    pub attempted: usize,
    pub successful: usize,
    /// The budget: cases per function and rebuild, and the deadline of a call.
    pub cases_per_fn: u32,
    pub timeout_ms: u64,
    pub seed: u64,
    pub tests: TestCounts,
}

/// The suite, as the split left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    /// The agents saw these.
    pub visible: usize,
    /// The rebuilds were checked against these afterwards.
    pub hidden: usize,
    /// Doctests that could not be converted: nothing used them.
    pub left_out: usize,
}

/// What the rebuilds cost.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    /// The sum of the costs known, in US dollars.
    pub known_usd: f64,
    /// Rebuilds whose agent reported no cost.
    pub unknown: usize,
}

/// Whether the harness was checked against itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calibration {
    pub passed: bool,
    /// Whether it ran with the budget the rebuilds were compared with.
    pub same_budget: bool,
}

/// The crate's tightness index: means over the functions counted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Index {
    /// Weighted by the size of each function's original body.
    pub weighted: Option<f64>,
    pub unweighted: Option<f64>,
    /// Functions counted, of those selected.
    pub counted: usize,
    pub selected: usize,
}

/// One target function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionReport {
    /// Its path, with the original names.
    pub path: String,
    pub file: PathBuf,
    pub line: usize,
    /// Its weight in the index.
    pub body_nodes: usize,
    #[serde(flatten)]
    pub status: Status,
    /// What `molde calibrate` concluded about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration: Option<Verdict>,
    /// Functions its original body uses whose bodies the agents could read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaked_helpers: Vec<String>,
    #[serde(default, skip_serializing_if = "Normalize::is_default")]
    pub normalize: Normalize,
    /// Absent when the harness skipped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<Metrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Gap>,
}

/// Whether a function counts in the index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Counted,
    /// The harness compared it, but its result does not say how tight its tests are.
    LeftOut {
        why: LeftOut,
    },
    /// The harness could not exercise it.
    Skipped {
        reason: String,
    },
}

/// Why a compared function has no tightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOut {
    /// The blank crate keeps its body: the rebuilds have the original's answer.
    BodyKept,
    /// The original does not always do the same thing.
    Nondeterministic,
    /// The generator misses too many mutants for its silence to mean anything.
    WeakGenerator,
    /// No rebuild counts: all of them overfit, or none was compared to the end.
    NoRebuilds,
}

/// The numbers of SPEC.md §6 for a function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    /// The rebuilds that count: successful, not overfit to it, and compared to the end or found
    /// to diverge.
    pub rebuilds: Vec<RebuildMetrics>,
    /// Those of them without a divergence.
    pub agreeing: usize,
    /// `agreeing` over `rebuilds`. Absent when the function is left out.
    pub tightness: Option<f64>,
    /// Its 95% Wilson interval.
    pub interval: Option<Interval>,
    /// The mean, over `rebuilds`, of the share of generated inputs on which each differs from
    /// the original.
    pub divergence_rate: Option<f64>,
    /// Successful rebuilds that overfit it, and why.
    pub overfit: Vec<Overfit>,
    /// Over the successful rebuilds.
    pub overfit_rate: Option<f64>,
    /// Rebuilds without a divergence whose comparison did not run to the end: no evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inconclusive: Vec<String>,
    pub consensus_k: u32,
    pub surprises: usize,
    pub ambiguities: usize,
    pub isolated: usize,
    pub set_aside: SetAside,
}

/// One rebuild against the original.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebuildMetrics {
    pub rebuild: String,
    pub cases: u32,
    /// Those of them on which it differed.
    pub diverging: u32,
    /// Distinct minimal divergences found.
    pub divergences: usize,
}

/// The evidence that a rebuild overfits a function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overfit {
    pub rebuild: String,
    /// Literals of the visible tests that it compares its input with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardcoded: Vec<String>,
    /// Hidden tests of the function that it fails.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_hidden: Vec<String>,
}

impl Report {
    pub fn new(inputs: &Inputs<'_>) -> Result<Self, ReportError> {
        let Inputs {
            run,
            extract,
            diff,
            gaps,
            calibration,
            proposals,
            ..
        } = *inputs;
        let functions = extract
            .targets
            .iter()
            .map(|entry| {
                let compared = diff
                    .targets
                    .iter()
                    .find(|t| t.path == entry.path)
                    .ok_or_else(|| ReportError::NotCompared(entry.path.clone()))?;
                let classified = gaps.functions.iter().find(|f| f.function == entry.path);
                function(inputs, entry, compared, classified)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let counted: Vec<(f64, usize)> = functions
            .iter()
            .filter_map(|f| Some((f.tightness()?, f.body_nodes)))
            .collect();
        let values: Vec<f64> = counted.iter().map(|(t, _)| *t).collect();
        let (attempted, successful) = (run.rebuilds.len(), run.successful_rebuilds().count());
        let hidden = extract.tests.iter().filter(|t| t.hidden).count();
        Ok(Self {
            schema_version: REPORT_SCHEMA_VERSION,
            run_id: run.run_id.to_string(),
            molde_version: env!("CARGO_PKG_VERSION").to_owned(),
            crate_name: run.target.crate_name.clone(),
            git_commit: run.target.git_commit.clone(),
            setup: Setup {
                agents: agents(run),
                blindness: run.config.rebuild.blindness,
                obfuscated: extract.renames.is_some(),
                attempted,
                successful,
                cases_per_fn: diff.cases_per_fn,
                timeout_ms: diff.timeout_ms,
                seed: run.config.rebuild.seed,
                tests: TestCounts {
                    visible: extract.tests.len() - hidden,
                    hidden,
                    left_out: extract.unconverted_doctests.len(),
                },
            },
            rebuild_rate: rate(successful, attempted),
            cost: Cost {
                known_usd: run.total_cost_usd(),
                unknown: run.rebuilds.iter().filter(|r| r.cost_usd.is_none()).count(),
            },
            calibration: calibration.map(|c| Calibration {
                passed: c.passed(),
                same_budget: c.cases_per_fn == diff.cases_per_fn && c.timeout_ms == diff.timeout_ms,
            }),
            index: Index {
                weighted: weighted_mean(&counted),
                unweighted: mean(&values),
                counted: counted.len(),
                selected: functions.len(),
            },
            functions,
            proposals: proposals.map(|p| p.proposals.clone()),
        })
    }

    /// The functions counted, the ones to look at first ahead: by divergence rate, which tells
    /// apart functions that a handful of rebuilds cannot (OPEN_QUESTIONS Q2), then by tightness.
    pub fn ranked(&self) -> Vec<(&FunctionReport, &Metrics)> {
        let mut ranked: Vec<_> = self
            .functions
            .iter()
            .filter(|f| f.status == Status::Counted)
            .filter_map(|f| Some((f, f.metrics.as_ref()?)))
            .collect();
        let compare = |a: Option<f64>, b: Option<f64>| {
            a.unwrap_or(0.0)
                .partial_cmp(&b.unwrap_or(0.0))
                .unwrap_or(Ordering::Equal)
        };
        ranked.sort_by(|(f, a), (g, b)| {
            compare(b.divergence_rate, a.divergence_rate)
                .then_with(|| compare(a.tightness, b.tightness))
                .then_with(|| f.path.cmp(&g.path))
        });
        ranked
    }

    /// The test proposed for a gap.
    pub fn proposal(&self, gap: &Gap) -> Option<&Proposal> {
        self.proposals.as_ref()?.iter().find(|p| p.gap == gap.id)
    }

    /// Every gap with its function: surprises first, then ambiguities, then isolated ones, and
    /// the ones with more inputs first. Not those of nondeterministic functions, whose
    /// divergences prove nothing.
    pub fn ranked_gaps(&self) -> Vec<(&FunctionReport, &Gap)> {
        let mut gaps: Vec<_> = self
            .functions
            .iter()
            .filter(|f| {
                f.status
                    != Status::LeftOut {
                        why: LeftOut::Nondeterministic,
                    }
            })
            .flat_map(|f| f.gaps.iter().map(move |g| (f, g)))
            .collect();
        // Stable: equal ones stay in the order of their ids.
        gaps.sort_by_key(|(_, g)| (g.kind, std::cmp::Reverse(g.inputs.len())));
        gaps
    }
}

impl FunctionReport {
    pub fn tightness(&self) -> Option<f64> {
        self.metrics.as_ref()?.tightness
    }
}

/// The agents that made the rebuilds, each once, in order.
fn agents(run: &RunManifest) -> Vec<AgentSpec> {
    let mut agents: Vec<AgentSpec> = Vec::new();
    for rebuild in &run.rebuilds {
        if !agents.contains(&rebuild.agent) {
            agents.push(rebuild.agent.clone());
        }
    }
    agents
}

fn rate(part: usize, whole: usize) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

fn function(
    inputs: &Inputs<'_>,
    entry: &TargetEntry,
    compared: &TargetDiff,
    classified: Option<&FunctionGaps>,
) -> Result<FunctionReport, ReportError> {
    let calibration = inputs
        .calibration
        .and_then(|c| c.targets.iter().find(|t| t.path == entry.path))
        .map(|t| t.verdict.clone());
    let mut out = FunctionReport {
        path: entry.path.clone(),
        file: entry.file.clone(),
        line: entry.line,
        body_nodes: entry.body_nodes,
        status: Status::Counted,
        calibration,
        leaked_helpers: entry.leaked_helpers.clone(),
        normalize: compared.normalize,
        metrics: None,
        gaps: Vec::new(),
    };
    if let Some(reason) = &compared.skipped {
        out.status = Status::Skipped {
            reason: reason.clone(),
        };
        return Ok(out);
    }
    let disagree = || ReportError::NotClassified(entry.path.clone());
    let classified = classified.ok_or_else(disagree)?;
    let known = |id: &String| classified.rebuilds.contains(id) || classified.overfit.contains(id);
    if compared.pairs.len() != classified.rebuilds.len() + classified.overfit.len()
        || !compared.pairs.iter().all(|p| known(&p.rebuild))
    {
        return Err(disagree());
    }
    let mut metrics = metrics(compared, classified, inputs.overfit);
    let left_out = if inputs.extract.body_kept(entry) {
        Some(LeftOut::BodyKept)
    } else {
        match &out.calibration {
            Some(Verdict::Nondeterministic) => Some(LeftOut::Nondeterministic),
            Some(Verdict::Weak { .. }) => Some(LeftOut::WeakGenerator),
            _ if metrics.rebuilds.is_empty() => Some(LeftOut::NoRebuilds),
            _ => None,
        }
    };
    if let Some(why) = left_out {
        out.status = Status::LeftOut { why };
        metrics.tightness = None;
        metrics.interval = None;
    }
    out.metrics = Some(metrics);
    out.gaps = classified.gaps.clone();
    Ok(out)
}

fn metrics(compared: &TargetDiff, classified: &FunctionGaps, overfit: &OverfitReport) -> Metrics {
    let mut rebuilds = Vec::new();
    let mut inconclusive = Vec::new();
    let mut rates = Vec::new();
    let mut agreeing = 0;
    for pair in &compared.pairs {
        if !classified.rebuilds.contains(&pair.rebuild) {
            continue;
        }
        // Finding nothing is evidence only when the whole budget was spent looking.
        if !pair.diverged() && pair.end != End::Completed {
            inconclusive.push(pair.rebuild.clone());
            continue;
        }
        agreeing += usize::from(!pair.diverged());
        rates.extend(pair.divergence_rate());
        rebuilds.push(RebuildMetrics {
            rebuild: pair.rebuild.clone(),
            cases: pair.cases,
            diverging: pair.diverging,
            divergences: pair.divergences,
        });
    }
    let count = |kind| classified.gaps.iter().filter(|g| g.kind == kind).count();
    Metrics {
        agreeing,
        tightness: rate(agreeing, rebuilds.len()),
        interval: wilson(agreeing, rebuilds.len()),
        divergence_rate: mean(&rates),
        overfit: classified
            .overfit
            .iter()
            .map(|id| evidence(overfit, id, &classified.function))
            .collect(),
        overfit_rate: rate(classified.overfit.len(), compared.pairs.len()),
        rebuilds,
        inconclusive,
        consensus_k: classified.consensus_k,
        surprises: count(GapKind::Surprise),
        ambiguities: count(GapKind::Ambiguity),
        isolated: count(GapKind::Isolated),
        set_aside: classified.set_aside,
    }
}

/// Why `rebuild` overfits `function`.
fn evidence(report: &OverfitReport, rebuild: &str, function: &str) -> Overfit {
    let mut out = Overfit {
        rebuild: rebuild.to_owned(),
        hardcoded: Vec::new(),
        failed_hidden: Vec::new(),
    };
    for entry in report.rebuilds.iter().filter(|r| r.rebuild == rebuild) {
        for hardcoding in entry.hardcoded.iter().filter(|h| h.function == function) {
            out.hardcoded
                .extend(hardcoding.literals.iter().map(|l| l.literal.clone()));
        }
        if let HiddenCheck::Ran { results, .. } = &entry.hidden {
            out.failed_hidden.extend(
                results
                    .iter()
                    .filter(|r| r.outcome.is_failure())
                    .filter(|r| r.functions.iter().any(|f| f == function))
                    .map(|r| r.id.clone()),
            );
        }
    }
    out
}
