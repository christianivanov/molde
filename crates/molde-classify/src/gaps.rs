//! `gaps.json`: the divergent inputs of each function, classified and clustered into gaps
//! (SPEC.md §5.5).
//!
//! Every divergent input was evaluated on the original and on every rebuild
//! (`evaluations.jsonl`). Here the rebuilds that overfit the function are left out, each input
//! gets a class from how the others split ([`GapKind`]), and the inputs with the same class, the
//! same outcome pattern and related shapes become one [`Gap`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use molde_core::config::ConsensusK;
use molde_diff::{EvaluationRecord, ORIG, Observation, Outcome};
use molde_extract::{Ty, UserType};
use serde::{Deserialize, Serialize};

use crate::overfit::OverfitReport;
use crate::shape::{Feature, features};

/// The `gaps.json` schema version.
pub const GAPS_SCHEMA_VERSION: u32 = 1;

/// The contents of `gaps.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GapsReport {
    pub schema_version: u32,
    /// The functions the harness exercised.
    pub functions: Vec<FunctionGaps>,
}

/// The gaps of one function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionGaps {
    /// Its path, with the original names.
    pub function: String,
    /// The rebuilds that count: successful, and not overfit to this function.
    pub rebuilds: Vec<String>,
    /// The successful rebuilds left out because they overfit it.
    pub overfit: Vec<String>,
    /// How many rebuilds must agree against the original for a surprise. More than there are
    /// `rebuilds` when there are too few to call one.
    pub consensus_k: u32,
    /// Surprises first, then ambiguities, then isolated; the most frequent first.
    pub gaps: Vec<Gap>,
    /// Divergent inputs that are in no gap.
    pub set_aside: SetAside,
}

/// Why some divergent inputs are in no gap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAside {
    /// Only rebuilds that overfit the function differ from the original.
    pub overfit_only: usize,
    /// No rebuild differed when the input ran again: nondeterminism, or a call near its deadline.
    pub not_reproduced: usize,
    /// Some side could not be evaluated.
    pub not_evaluated: usize,
}

/// How the rebuilds split on an input. In the order gaps are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// At least `consensus_k` rebuilds agree with each other and not with the original: a
    /// hidden requirement, or a bug.
    Surprise,
    /// Two or more rebuilds differ from the original, without that consensus: the tests leave
    /// the case open.
    Ambiguity,
    /// One rebuild differs from the original, and the others do what it does.
    Isolated,
}

impl fmt::Display for GapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Surprise => "surprise",
            Self::Ambiguity => "ambiguity",
            Self::Isolated => "isolated",
        })
    }
}

/// Divergences of one function with the same cause, as far as molde can tell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    /// `g00`, `g01`...: unique in the run.
    pub id: String,
    pub kind: GapKind,
    /// What is special about its inputs: every one of them has these features.
    pub shape: Vec<Feature>,
    /// The simplest of its inputs, as `Debug` text and as JSON: a tuple of the arguments.
    pub input: String,
    pub input_json: serde_json::Value,
    /// What the original does on `input`.
    pub original: Observation,
    /// What the rebuilds that count do on `input`, one entry per behavior, the most common first.
    pub behaviors: Vec<Behavior>,
    /// Every divergent input in the gap, `input` first.
    pub inputs: Vec<String>,
}

impl Gap {
    /// The rebuilds that differ from the original on the gap's input: the ones a test for it
    /// should fail on.
    pub fn divergent(&self) -> Vec<&str> {
        self.behaviors
            .iter()
            .filter(|b| !b.as_original)
            .flat_map(|b| b.rebuilds.iter().map(String::as_str))
            .collect()
    }
}

/// Rebuilds that do the same on an input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Behavior {
    pub rebuilds: Vec<String>,
    /// What the first of them did; the others agree with it under the function's normalizers.
    pub did: Observation,
    /// Whether it is what the original did.
    pub as_original: bool,
}

/// A function to classify.
#[derive(Debug, Clone, Copy)]
pub struct Function<'a> {
    pub path: &'a str,
    /// The types of its arguments.
    pub inputs: &'a [&'a Ty],
    /// The successful rebuilds the harness compared, in order.
    pub rebuilds: &'a [String],
}

/// What an observation is, for the outcome pattern: `Ok` and `Err`, or `Some` and `None`, are as
/// different as returning and panicking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Outcomes {
    Value,
    Ok,
    Err,
    Some,
    None,
    Panic,
    Timeout,
    Crash,
}

fn outcome_kind(did: &Observation) -> Outcomes {
    match did {
        // Canonical text: a string value starts with a quote, so it is not taken for these.
        Observation::Value(v) if v.starts_with("Ok(") => Outcomes::Ok,
        Observation::Value(v) if v.starts_with("Err(") => Outcomes::Err,
        Observation::Value(v) if v.starts_with("Some(") => Outcomes::Some,
        Observation::Value(v) if v == "None" => Outcomes::None,
        Observation::Value(_) => Outcomes::Value,
        Observation::Panic(_) => Outcomes::Panic,
        Observation::Timeout => Outcomes::Timeout,
        Observation::Crash(_) => Outcomes::Crash,
    }
}

/// How an input splits the rebuilds, or why it is set aside.
enum Split<'a> {
    Diverges {
        kind: GapKind,
        original: &'a Outcome,
        /// The rebuilds that count, by group.
        groups: Vec<Vec<&'a Outcome>>,
    },
    OverfitOnly,
    NotReproduced,
    NotEvaluated,
}

fn split<'a>(record: &'a EvaluationRecord, rebuilds: &[String], consensus_k: u32) -> Split<'a> {
    let find = |side: &str| record.outcomes.iter().find(|o| o.side == side);
    let counted: Option<Vec<&Outcome>> = rebuilds.iter().map(|r| find(r)).collect();
    let (Some(original), Some(counted), None) = (find(ORIG), counted, &record.error) else {
        return Split::NotEvaluated;
    };
    let mut by_group: BTreeMap<usize, Vec<&Outcome>> = BTreeMap::new();
    for outcome in counted {
        by_group.entry(outcome.group).or_default().push(outcome);
    }
    let differ = || by_group.iter().filter(|(g, _)| **g != original.group);
    let differing: usize = differ().map(|(_, members)| members.len()).sum();
    let largest = differ()
        .map(|(_, members)| members.len())
        .max()
        .unwrap_or(0);
    let kind = match differing {
        0 if record.outcomes.iter().any(|o| o.group != original.group) => {
            return Split::OverfitOnly;
        }
        0 => return Split::NotReproduced,
        _ if largest as u64 >= u64::from(consensus_k) => GapKind::Surprise,
        1 => GapKind::Isolated,
        _ => GapKind::Ambiguity,
    };
    let mut groups: Vec<Vec<&Outcome>> = by_group.into_values().collect();
    // Stable: equal sizes stay in the order of their first rebuild.
    groups.sort_by_key(|members| std::cmp::Reverse(members.len()));
    Split::Diverges {
        kind,
        original,
        groups,
    }
}

/// What makes two inputs candidates for one gap: the class, what the original did, and which
/// rebuilds differ from it, doing what.
type Pattern = (GapKind, Outcomes, Vec<(String, Outcomes)>);

struct Candidate<'a> {
    record: &'a EvaluationRecord,
    shape: BTreeSet<Feature>,
    original: &'a Outcome,
    groups: Vec<Vec<&'a Outcome>>,
}

/// Classifies the divergent inputs of `functions` (in `evaluations`) and clusters them.
///
/// Two inputs with the same [`Pattern`] are one gap when the shape of one contains the other's:
/// the pattern appears without the extra features, so they are not what causes it. An input with
/// features that no simpler input explains starts a gap of its own.
pub fn classify(
    functions: &[Function<'_>],
    types: &[UserType],
    evaluations: &[EvaluationRecord],
    overfit: &OverfitReport,
    consensus: ConsensusK,
) -> GapsReport {
    let mut next_id = 0;
    let functions = functions
        .iter()
        .map(|f| {
            let (out, rebuilds): (Vec<String>, Vec<String>) = f
                .rebuilds
                .iter()
                .cloned()
                .partition(|r| overfit.is_overfit(r, f.path));
            let consensus_k = consensus.resolve(u32::try_from(rebuilds.len()).unwrap_or(u32::MAX));
            let mut set_aside = SetAside::default();
            let mut patterns: BTreeMap<Pattern, Vec<Candidate<'_>>> = BTreeMap::new();
            for record in evaluations.iter().filter(|e| e.function == f.path) {
                match split(record, &rebuilds, consensus_k) {
                    Split::OverfitOnly => set_aside.overfit_only += 1,
                    Split::NotReproduced => set_aside.not_reproduced += 1,
                    Split::NotEvaluated => set_aside.not_evaluated += 1,
                    Split::Diverges {
                        kind,
                        original,
                        groups,
                    } => {
                        let mut differing: Vec<(String, Outcomes)> = groups
                            .iter()
                            .flatten()
                            .filter(|o| o.group != original.group)
                            .map(|o| (o.side.clone(), outcome_kind(&o.did)))
                            .collect();
                        differing.sort();
                        patterns
                            .entry((kind, outcome_kind(&original.did), differing))
                            .or_default()
                            .push(Candidate {
                                record,
                                shape: features(&record.input_json, f.inputs, types),
                                original,
                                groups,
                            });
                    }
                }
            }
            let mut gaps: Vec<Gap> = patterns
                .into_iter()
                .flat_map(|((kind, ..), candidates)| cluster(kind, candidates))
                .collect();
            gaps.sort_by(|a, b| {
                (a.kind, b.inputs.len(), a.input.len(), &a.input).cmp(&(
                    b.kind,
                    a.inputs.len(),
                    b.input.len(),
                    &b.input,
                ))
            });
            for gap in &mut gaps {
                gap.id = format!("g{next_id:02}");
                next_id += 1;
            }
            FunctionGaps {
                function: f.path.to_owned(),
                rebuilds,
                overfit: out,
                consensus_k,
                gaps,
                set_aside,
            }
        })
        .collect();
    GapsReport {
        schema_version: GAPS_SCHEMA_VERSION,
        functions,
    }
}

/// The gaps among inputs with the same pattern.
fn cluster(kind: GapKind, mut candidates: Vec<Candidate<'_>>) -> Vec<Gap> {
    // The simplest first: each gap starts with its simplest input, and has only its features.
    candidates.sort_by(|a, b| {
        let key = |c: &Candidate<'_>| (c.shape.len(), !c.record.shrunk, c.record.input.len());
        (key(a), &a.record.input).cmp(&(key(b), &b.record.input))
    });
    let mut gaps: Vec<(BTreeSet<Feature>, Gap)> = Vec::new();
    for c in candidates {
        if let Some((_, gap)) = gaps.iter_mut().find(|(shape, _)| shape.is_subset(&c.shape)) {
            gap.inputs.push(c.record.input.clone());
            continue;
        }
        let behaviors = c
            .groups
            .iter()
            .map(|members| Behavior {
                rebuilds: members.iter().map(|o| o.side.clone()).collect(),
                did: members[0].did.clone(),
                as_original: members[0].group == c.original.group,
            })
            .collect();
        let gap = Gap {
            id: String::new(),
            kind,
            shape: c.shape.iter().copied().collect(),
            input: c.record.input.clone(),
            input_json: c.record.input_json.clone(),
            original: c.original.did.clone(),
            behaviors,
            inputs: vec![c.record.input.clone()],
        };
        gaps.push((c.shape, gap));
    }
    gaps.into_iter().map(|(_, gap)| gap).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::overfit::{HiddenCheck, OVERFIT_SCHEMA_VERSION, RebuildOverfit};

    const F: &str = "crate::f";

    /// An evaluation of `f(x: i32)`: the original's value, then each rebuild's; `!` is a panic.
    fn evaluation(x: i32, did: &[&str]) -> EvaluationRecord {
        let outcomes = did
            .iter()
            .enumerate()
            .map(|(i, d)| Outcome {
                side: i
                    .checked_sub(1)
                    .map_or(ORIG.to_owned(), |r| format!("r{r:02}")),
                did: match *d {
                    "!" => Observation::Panic(None),
                    v => Observation::Value(v.to_owned()),
                },
                group: did.iter().position(|other| other == d).unwrap(),
            })
            .collect();
        EvaluationRecord {
            function: F.into(),
            input: format!("({x},)"),
            input_json: json!([x]),
            replay: x.to_string(),
            shrunk: true,
            found_by: vec!["r00".into()],
            outcomes,
            error: None,
        }
    }

    fn overfit(rebuilds: &[&str]) -> OverfitReport {
        OverfitReport {
            schema_version: OVERFIT_SCHEMA_VERSION,
            hidden_tests: 0,
            min_hardcoded_literals: 3,
            rebuilds: rebuilds
                .iter()
                .map(|r| RebuildOverfit {
                    rebuild: (*r).into(),
                    hidden: HiddenCheck::NoHiddenTests,
                    hardcoded: Vec::new(),
                    overfit: vec![F.into()],
                })
                .collect(),
        }
    }

    fn run(evaluations: &[EvaluationRecord], out: &[&str], k: ConsensusK) -> FunctionGaps {
        let n = evaluations[0].outcomes.len() - 1;
        let rebuilds: Vec<String> = (0..n).map(|i| format!("r{i:02}")).collect();
        let i32_ty = Ty::Prim { name: "i32".into() };
        let function = Function {
            path: F,
            inputs: &[&i32_ty],
            rebuilds: &rebuilds,
        };
        let report = classify(&[function], &[], evaluations, &overfit(out), k);
        report.functions.into_iter().next().unwrap()
    }

    fn kind(did: &[&str]) -> GapKind {
        let found = run(&[evaluation(1, did)], &[], ConsensusK::Auto);
        assert_eq!(found.gaps.len(), 1);
        found.gaps[0].kind
    }

    #[test]
    fn the_split_decides_the_class() {
        // n = 5: consensus needs 4.
        assert_eq!(kind(&["0", "1", "1", "1", "1", "1"]), GapKind::Surprise);
        assert_eq!(kind(&["0", "1", "1", "1", "1", "0"]), GapKind::Surprise);
        assert_eq!(kind(&["0", "!", "!", "!", "!", "2"]), GapKind::Surprise);
        assert_eq!(kind(&["0", "1", "1", "1", "0", "0"]), GapKind::Ambiguity);
        assert_eq!(kind(&["0", "1", "2", "3", "4", "5"]), GapKind::Ambiguity);
        assert_eq!(kind(&["0", "0", "0", "1", "0", "0"]), GapKind::Isolated);
        // Most agree with the original, but two do not.
        assert_eq!(
            kind(&["0", "0", "0", "0", "0", "1", "1"]),
            GapKind::Ambiguity
        );
        // Too few rebuilds for a consensus, even if they all agree.
        assert_eq!(kind(&["0", "1", "1"]), GapKind::Ambiguity);
        assert_eq!(kind(&["0", "1", "1", "1"]), GapKind::Surprise);
        assert_eq!(kind(&["0", "1"]), GapKind::Isolated);
        let fixed = run(
            &[evaluation(1, &["0", "1", "1", "0", "0", "0"])],
            &[],
            ConsensusK::Fixed(2),
        );
        assert_eq!(fixed.gaps[0].kind, GapKind::Surprise);
        assert_eq!(fixed.consensus_k, 2);
    }

    #[test]
    fn overfit_rebuilds_do_not_count() {
        // Four agree against the original, but two of them overfit: of the three left, two.
        let did = ["0", "1", "1", "1", "1", "0"];
        let found = run(&[evaluation(1, &did)], &["r00", "r01"], ConsensusK::Auto);
        assert_eq!(found.rebuilds, ["r02", "r03", "r04"]);
        assert_eq!(found.overfit, ["r00", "r01"]);
        assert_eq!(found.consensus_k, 3);
        assert_eq!(found.gaps[0].kind, GapKind::Ambiguity);
        assert_eq!(found.gaps[0].divergent(), ["r02", "r03"]);

        let only = run(
            &[evaluation(1, &["0", "1", "0", "0"])],
            &["r00"],
            ConsensusK::Auto,
        );
        assert!(only.gaps.is_empty());
        assert_eq!(only.set_aside.overfit_only, 1);
    }

    #[test]
    fn inputs_that_prove_nothing_are_set_aside() {
        let mut broken = evaluation(2, &["0", "1", "0"]);
        broken.error = Some("the evaluation ran past its time limit".into());
        let mut partial = evaluation(3, &["0", "1", "0"]);
        partial.outcomes.pop();
        let found = run(
            &[evaluation(1, &["0", "0", "0"]), broken, partial],
            &[],
            ConsensusK::Auto,
        );
        assert!(found.gaps.is_empty());
        assert_eq!(
            found.set_aside,
            SetAside {
                overfit_only: 0,
                not_reproduced: 1,
                not_evaluated: 2
            }
        );
    }

    #[test]
    fn a_simpler_input_explains_the_ones_with_more_features() {
        let isolated = ["0", "0", "1", "0"];
        let found = run(
            &[
                evaluation(i32::MIN, &isolated),
                evaluation(-7, &isolated),
                evaluation(-3, &isolated),
                // Another rebuild: another gap, though the shape is the same.
                evaluation(-5, &["0", "1", "0", "0"]),
                // The same rebuild panics instead: another gap.
                evaluation(9, &["0", "0", "!", "0"]),
            ],
            &[],
            ConsensusK::Auto,
        );
        let gaps: Vec<(&str, &str, &[Feature], usize)> = found
            .gaps
            .iter()
            .map(|g| {
                (
                    g.id.as_str(),
                    g.input.as_str(),
                    g.shape.as_slice(),
                    g.inputs.len(),
                )
            })
            .collect();
        assert_eq!(
            gaps,
            [
                ("g00", "(-3,)", &[Feature::Negative][..], 3),
                ("g01", "(9,)", &[][..], 1),
                ("g02", "(-5,)", &[Feature::Negative][..], 1),
            ]
        );
        assert_eq!(
            found.gaps[0].inputs,
            ["(-3,)", "(-7,)", &format!("({},)", i32::MIN)]
        );
    }

    #[test]
    fn unrelated_shapes_are_different_gaps() {
        let isolated = ["0", "1", "0", "0"];
        let found = run(
            &[evaluation(i32::MAX, &isolated), evaluation(-1, &isolated)],
            &[],
            ConsensusK::Auto,
        );
        let shapes: Vec<&[Feature]> = found.gaps.iter().map(|g| g.shape.as_slice()).collect();
        assert_eq!(shapes, [&[Feature::Negative][..], &[Feature::Boundary][..]]);
    }

    #[test]
    fn gaps_list_behaviors_and_surprises_first() {
        let found = run(
            &[
                evaluation(1, &["Some(0)", "None", "Some(0)", "Some(0)", "Some(0)"]),
                evaluation(2, &["Some(0)", "Some(1)", "None", "None", "None"]),
            ],
            &[],
            ConsensusK::Auto,
        );
        assert_eq!(found.gaps[0].kind, GapKind::Surprise);
        assert_eq!(found.gaps[0].input, "(2,)");
        assert_eq!(found.gaps[1].kind, GapKind::Isolated);
        let behavior = |rebuilds: &[&str], did: &str, as_original| Behavior {
            rebuilds: rebuilds.iter().map(|r| (*r).to_owned()).collect(),
            did: Observation::Value(did.into()),
            as_original,
        };
        assert_eq!(
            found.gaps[0].behaviors,
            [
                behavior(&["r01", "r02", "r03"], "None", false),
                behavior(&["r00"], "Some(1)", false),
            ]
        );
        assert_eq!(
            found.gaps[1].behaviors,
            [
                behavior(&["r01", "r02", "r03"], "Some(0)", true),
                behavior(&["r00"], "None", false),
            ]
        );
        let json = serde_json::to_value(&found).unwrap();
        assert_eq!(json["gaps"][0]["kind"], "surprise");
        assert_eq!(serde_json::from_value::<FunctionGaps>(json).unwrap(), found);
    }
}
