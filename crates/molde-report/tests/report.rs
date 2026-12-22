//! The metrics and the renderings, on a run written by hand.

#![allow(clippy::unwrap_used)]

use molde_classify::{GapsReport, OverfitReport};
use molde_core::config::{AgentSpec, Config};
use molde_core::run::{RebuildId, RebuildRecord, RebuildStatus, RunManifest, TargetInfo};
use molde_diff::{CalibrationReport, DiffReport};
use molde_extract::ExtractReport;
use molde_propose::ProposalsReport;
use molde_report::{Inputs, LeftOut, Report, ReportError, Status, markdown, terminal};
use serde_json::{Value, json};
use time::OffsetDateTime;

struct Run {
    manifest: RunManifest,
    extract: ExtractReport,
    diff: DiffReport,
    overfit: OverfitReport,
    gaps: GapsReport,
    calibration: Option<CalibrationReport>,
    proposals: Option<ProposalsReport>,
}

impl Run {
    fn report(&self) -> Result<Report, ReportError> {
        Report::new(&Inputs {
            run: &self.manifest,
            extract: &self.extract,
            diff: &self.diff,
            overfit: &self.overfit,
            gaps: &self.gaps,
            calibration: self.calibration.as_ref(),
            proposals: self.proposals.as_ref(),
        })
    }
}

fn target(name: &str, line: usize, nodes: usize) -> Value {
    json!({
        "path": format!("crate::{name}"), "public_path": format!("demo::{name}"), "self_ty": null,
        "file": "src/lib.rs", "line": line, "column": 8, "body_nodes": nodes, "skipped": []
    })
}

/// A pair that ran its 100 cases, `diverging` of them different.
fn pair(rebuild: &str, diverging: u32) -> Value {
    json!({
        "rebuild": rebuild, "seed": 1, "cases": 100, "diverging": diverging, "hung": 0,
        "divergences": u32::from(diverging > 0), "end": "completed"
    })
}

fn classified(name: &str, rebuilds: &[&str], overfit: &[&str], gaps: Value) -> Value {
    json!({
        "function": format!("crate::{name}"), "rebuilds": rebuilds, "overfit": overfit,
        "consensus_k": 3, "gaps": gaps,
        "set_aside": {"overfit_only": 0, "not_reproduced": 0, "not_evaluated": 0}
    })
}

/// Five rebuilds, one of which does not pass, of a crate with four functions:
/// - `loose` (30 nodes): r00 and r01 differ, r03 overfits it, r02 agrees;
/// - `tight` (10 nodes): all agree, but the comparison with r03 was cut;
/// - `kept`: its body stayed in the blank crate;
/// - `odd`: skipped.
fn run() -> Run {
    let mut manifest = RunManifest::new(
        OffsetDateTime::UNIX_EPOCH,
        TargetInfo {
            crate_name: "demo".into(),
            path: "demo".into(),
            git_commit: None,
        },
        Config::default(),
    );
    manifest.rebuilds = (0..5)
        .map(|i| RebuildRecord {
            id: RebuildId::new(i).unwrap(),
            agent: AgentSpec::Mock,
            status: if i == 4 {
                RebuildStatus::DidNotCompile
            } else {
                RebuildStatus::PassedVisible
            },
            turns: 1,
            tokens: None,
            cost_usd: (i < 2).then_some(0.25),
            wall_secs: 1.0,
        })
        .collect();

    let mut loose = target("loose", 1, 30);
    loose["leaked_helpers"] = json!(["crate::shared"]);
    let mut odd = target("odd", 9, 5);
    odd["skipped"] = json!(["it is `async`"]);
    let extract = json!({
        "schema_version": 1,
        "targets": [target("tight", 3, 10), loose, target("kept", 5, 7), odd],
        "changes": [
            {"path": "crate::tight", "file": "src/lib.rs", "line": 3, "action": "blanked_target"},
            {"path": "crate::kept", "file": "src/lib.rs", "line": 5, "action": "kept_const_eval"},
        ],
        "tests": [
            {"id": "crate::tests::a", "group": "unit", "hidden": false},
            {"id": "crate::tests::b", "group": "unit", "hidden": true},
            {"id": "crate::tests::c", "group": "unit", "hidden": false},
        ],
        "unconverted_doctests": [], "renames": null
    });
    let mut cut = pair("r03", 0);
    cut["cases"] = json!(7);
    cut["end"] = json!("aborted");
    cut["reason"] = json!("more than 4 calls did not return");
    let agree = |ids: &[&str]| ids.iter().map(|id| pair(id, 0)).collect::<Vec<_>>();
    let mut tight = agree(&["r00", "r01", "r02"]);
    tight.push(cut);
    let diff = json!({
        "schema_version": 4, "cases_per_fn": 100, "timeout_ms": 200,
        "targets": [
            {"path": "crate::tight", "pairs": tight},
            {"path": "crate::loose",
             "pairs": [pair("r00", 50), pair("r01", 10), pair("r02", 0), pair("r03", 100)]},
            {"path": "crate::kept", "pairs": agree(&["r00", "r01", "r02", "r03"])},
            {"path": "crate::odd", "skipped": "not eligible: it is `async`"},
        ]
    });
    let quiet =
        |id: &str| json!({"rebuild": id, "hidden": {"status": "no_hidden_tests"}, "overfit": []});
    let overfit = json!({
        "schema_version": 1, "hidden_tests": 1, "min_hardcoded_literals": 3,
        "rebuilds": [quiet("r00"), quiet("r01"), quiet("r02"), {
            "rebuild": "r03", "overfit": ["crate::loose"],
            "hidden": {"status": "ran", "timed_out": false, "results": [
                {"id": "crate::tests::b", "outcome": "failed", "functions": ["crate::loose"]}
            ]},
            "hardcoded": [{"function": "crate::loose", "literals": [
                {"literal": "\"a|b`c\"", "in_fn": "loose"}
            ]}]
        }]
    });
    let gaps = json!({
        "schema_version": 1,
        "functions": [
            classified("tight", &["r00", "r01", "r02", "r03"], &[], json!([])),
            classified("loose", &["r00", "r01", "r02"], &["r03"], json!([{
                "id": "g00", "kind": "ambiguity", "shape": ["negative"],
                "input": "(-1, \"|\")", "input_json": [-1, "|"],
                "original": {"value": "0"},
                "behaviors": [
                    {"rebuilds": ["r00"], "did": {"value": "1"}, "as_original": false},
                    {"rebuilds": ["r01"], "did": {"panic": null}, "as_original": false},
                    {"rebuilds": ["r02"], "did": {"value": "0"}, "as_original": true},
                ],
                "inputs": ["(-1, \"|\")", "(-2, \"\")"]
            }])),
            classified("kept", &["r00", "r01", "r02", "r03"], &[], json!([])),
        ]
    });
    Run {
        manifest,
        extract: serde_json::from_value(extract).unwrap(),
        diff: serde_json::from_value(diff).unwrap(),
        overfit: serde_json::from_value(overfit).unwrap(),
        gaps: serde_json::from_value(gaps).unwrap(),
        calibration: None,
        proposals: None,
    }
}

fn calibrated(verdict: Value) -> CalibrationReport {
    let mut target = json!({"path": "crate::tight"});
    target["verdict"] = verdict;
    serde_json::from_value(json!({
        "schema_version": 1, "cases_per_fn": 100, "timeout_ms": 200, "mutants_per_fn": 8,
        "min_kill_rate": 0.5, "targets": [target]
    }))
    .unwrap()
}

#[test]
fn the_metrics_of_the_spec() {
    let report = run().report().unwrap();
    assert_eq!(report.rebuild_rate, Some(0.8));
    assert_eq!((report.cost.known_usd, report.cost.unknown), (0.5, 3));
    assert_eq!(
        (report.setup.tests.visible, report.setup.tests.hidden),
        (2, 1)
    );

    let loose = report.functions[1].metrics.as_ref().unwrap();
    assert_eq!((loose.agreeing, loose.rebuilds.len()), (1, 3));
    assert_eq!(loose.tightness, Some(1.0 / 3.0));
    assert!((loose.divergence_rate.unwrap() - 0.2).abs() < 1e-12);
    assert_eq!(loose.overfit_rate, Some(0.25));
    assert_eq!(loose.overfit[0].failed_hidden, ["crate::tests::b"]);
    assert_eq!(loose.overfit[0].hardcoded, ["\"a|b`c\""]);
    assert_eq!((loose.surprises, loose.ambiguities), (0, 1));

    // Agreeing until the comparison was cut is no evidence.
    let tight = report.functions[0].metrics.as_ref().unwrap();
    assert_eq!(tight.inconclusive, ["r03"]);
    assert_eq!((tight.agreeing, tight.rebuilds.len()), (3, 3));

    // The agents could read `kept`, so its agreement says nothing.
    let kept = &report.functions[2];
    assert_eq!(
        kept.status,
        Status::LeftOut {
            why: LeftOut::BodyKept
        }
    );
    assert_eq!(kept.tightness(), None);

    // (1/3 × 30 + 1 × 10) / 40, and (1/3 + 1) / 2.
    assert!((report.index.weighted.unwrap() - 0.5).abs() < 1e-12);
    assert!((report.index.unweighted.unwrap() - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!((report.index.counted, report.index.selected), (2, 4));
    let ranked: Vec<&str> = report
        .ranked()
        .iter()
        .map(|(f, _)| f.path.as_str())
        .collect();
    assert_eq!(ranked, ["crate::loose", "crate::tight"]);

    let text = serde_json::to_string(&report).unwrap();
    assert_eq!(serde_json::from_str::<Report>(&text).unwrap(), report);
}

#[test]
fn the_calibration_decides_what_counts() {
    let mut run = run();
    let mut status = |verdict: Value| {
        run.calibration = Some(calibrated(verdict));
        let report = run.report().unwrap();
        (report.functions[0].status.clone(), report)
    };
    let (weak, report) = status(json!({"verdict": "weak", "kill_rate": 0.25}));
    assert_eq!(
        weak,
        Status::LeftOut {
            why: LeftOut::WeakGenerator
        }
    );
    assert_eq!(report.index.counted, 1);
    assert!(!report.calibration.unwrap().passed);
    let text = markdown(&report);
    assert!(text.contains("it noticed 25% of the mutants"), "{text}");

    let (odd, _) = status(json!({"verdict": "nondeterministic"}));
    assert_eq!(
        odd,
        Status::LeftOut {
            why: LeftOut::Nondeterministic
        }
    );
    let (fine, report) = status(json!({"verdict": "calibrated", "kill_rate": 1.0}));
    assert_eq!(fine, Status::Counted);
    assert!(markdown(&report).contains("| Calibration | passed |"));
    // Nothing to say about a calibration that passed.
    assert!(!terminal(&report).contains("calibration"));
}

#[test]
fn a_calibration_with_another_budget_is_called_out() {
    let mut run = run();
    let mut calibration = calibrated(json!({"verdict": "calibrated", "kill_rate": 1.0}));
    calibration.cases_per_fn = 5;
    run.calibration = Some(calibration);
    let text = terminal(&run.report().unwrap());
    assert!(text.contains("run with another budget"), "{text}");
}

#[test]
fn the_markdown_never_shows_a_bare_number() {
    let text = markdown(&run().report().unwrap());
    let has = |part: &str| assert!(text.contains(part), "no `{part}` in:\n{text}");
    has(
        "Under a budget of 100 cases per function, with 5 rebuilds at blindness level L0, 50% of \
         independent implementations were behaviorally indistinguishable from the original (mean \
         over 2 functions, weighted by size; 67% unweighted).",
    );
    has("| Rebuilds | 5 attempted, 4 successful (rebuild rate 80%) |");
    has("| Cost of the rebuilds | $0.50, and 3 not reported |");
    has("| `crate::loose` | 0.33 [0.06, 0.79] | 1 of 3 | 20% | 1 | 0 | 1 | 0 |");
    has("literals of the visible tests (`` \"a|b`c\" ``) and fails hidden tests");
    has("the agents could read code that the original uses (`crate::shared`)");
    has("r03 not counted: the comparison did not run to the end");
    has("### g00: ambiguity in `crate::loose`");
    has("On `(-1, \"|\")` (negative), and 1 input like it:");
    has("| **original** | `returns 0` |");
    has("| r01 | `panics` |");
    has("2 of 4 selected functions do not count in the index.");
    has("- `crate::kept`: the blank crate had to keep its body");
    has("- `crate::odd`: skipped: not eligible: it is `async`");
    // The split is part of what was measured.
    has("The agents saw 2 of 3 tests.");
    assert!(!text.to_lowercase().contains("your tests are"), "{text}");
}

#[test]
fn the_gaps_show_their_tests() {
    let mut run = run();
    assert!(!markdown(&run.report().unwrap()).contains("Proposed tests"));
    let mut propose = |verdict: Value| {
        let mut proposal = json!({
            "gap": "g00", "kind": "ambiguity", "function": "crate::loose",
            "name": "loose_g00", "test": "#[test]\nfn loose_g00() {}\n"
        });
        let fields = proposal.as_object_mut().unwrap();
        fields.extend(verdict.as_object().unwrap().clone());
        run.proposals = Some(
            serde_json::from_value(json!({"schema_version": 1, "proposals": [proposal]})).unwrap(),
        );
        run.report().unwrap()
    };
    let report = propose(json!({"verdict": "accepted", "kills": ["r00", "r01"]}));
    let text = markdown(&report);
    assert!(
        text.contains(
            "This test passes on the original and fails on r00, r01:\n\n\
             ```rust\n#[test]\nfn loose_g00() {}\n```\n"
        ),
        "{text}"
    );
    assert!(text.contains("| Proposed tests | 1 accepted, for 1 gap |"));
    assert!(terminal(&report).contains("proposed tests: 1 accepted, for 1 gap\n"));

    let text = markdown(&propose(
        json!({"verdict": "rejected", "reason": "it hangs"}),
    ));
    assert!(text.contains("No test proposed: it hangs."), "{text}");
    assert!(!text.contains("```rust"), "{text}");
}

#[test]
fn the_terminal_summary() {
    let text = terminal(&run().report().unwrap());
    assert!(text.starts_with("Under a budget of 100 cases"), "{text}");
    assert!(text.contains("calibration: not run"), "{text}");
    assert!(
        text.contains(
            "  crate::loose  tightness 0.33 [0.06, 0.79] (1 of 3 rebuilds), differ on 20% of \
             inputs, ambiguity: 1, overfit: 1\n"
        ),
        "{text}"
    );
    assert!(text.contains("not measured, 2 of 4:"), "{text}");
}

#[test]
fn files_that_do_not_go_together_are_refused() {
    let mut stale = run();
    stale.gaps.functions[1].rebuilds.pop();
    assert_eq!(
        stale.report(),
        Err(ReportError::NotClassified("crate::loose".into()))
    );
    let mut stale = run();
    stale.diff.targets.remove(0);
    assert_eq!(
        stale.report(),
        Err(ReportError::NotCompared("crate::tight".into()))
    );
}

#[test]
fn a_run_with_nothing_to_measure_says_so() {
    let mut run = run();
    run.extract.targets.truncate(4);
    run.extract.targets.drain(..2);
    let report = run.report().unwrap();
    assert_eq!(report.index.weighted, None);
    assert!(markdown(&report).contains("no function has a tightness to report"));
}
