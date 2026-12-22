//! `molde calibrate`: the harness checks itself before its results count (SPEC.md §5.4,
//! ADR-001). Identity: the original against a verbatim copy of itself must not diverge.
//! Sensitivity: the original against mutants of itself must catch enough of them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use molde_diff::{
    BUILD_TIMEOUT, CALIBRATION_SCHEMA_VERSION, CalibrationReport, CheckRun, HarnessSpec, MUTANT,
    MutantRun, PairArgs, PairRun, Planned, Sizes, TargetCalibration, Verdict, build_locating,
    copy_crate, generate, mutant_id, pair_limit, pair_seed, run_pair, verdict,
};
use molde_extract::{CrateSource, MutantPlan, MutationTarget, mutant_at, mutants};

use crate::harness::{
    clear, describe, ensure_original, exercised, extract_report, planned, sandbox,
};
use crate::runs::{load_config, open_run};

/// The id of the original's verbatim copy in the calibration harness.
const COPY: &str = "c00";

/// How many times the harness is built again without the mutants that did not compile.
const MAX_REBUILDS: usize = 4;

pub struct Options {
    pub run: Option<String>,
}

/// Runs the calibration. `Ok(false)` when it failed: some function is nondeterministic or its
/// generator too weak.
pub fn calibrate(options: &Options) -> anyhow::Result<bool> {
    let (current, root) = load_config()?;
    let (layout, manifest) = open_run(&root, options.run.as_deref())?;
    let config = manifest.config.clone();
    // As for `molde diff`: the budget and the normalizers as molde.toml has them now.
    let diff = &current.diff;
    let settings = current.calibrate;
    let report = extract_report(&layout)?;
    let planned = planned(&report, diff);
    let mut targets = exercised(&planned);

    let mut out = CalibrationReport {
        schema_version: CALIBRATION_SCHEMA_VERSION,
        cases_per_fn: diff.cases_per_fn,
        timeout_ms: diff.timeout_ms,
        mutants_per_fn: settings.mutants_per_fn,
        min_kill_rate: settings.min_kill_rate,
        targets: Vec::new(),
    };

    if !targets.is_empty() {
        ensure_original(&layout, &manifest)?;
        let original = layout.original();
        let work = layout.calibration();
        clear(&work)?;

        // The mutant crate: the original with every mutant in it, behind a switch.
        let source = CrateSource::load(&original)?;
        let lib_root = source
            .modules()
            .first()
            .map(|m| m.file.clone())
            .context("the original has no library root")?;
        let to_mutate: Vec<MutationTarget> = report
            .targets
            .iter()
            .filter(|entry| targets.iter().any(|t| t.path == entry.path))
            .map(|entry| MutationTarget {
                path: entry.path.clone(),
                file: entry.file.clone(),
                line: entry.line,
            })
            .collect();
        let mut files: BTreeMap<PathBuf, String> = BTreeMap::new();
        for file in to_mutate.iter().map(|t| &t.file).chain([&lib_root]) {
            let text = std::fs::read_to_string(original.join(file))
                .with_context(|| format!("cannot read {}", file.display()))?;
            files.insert(file.clone(), text);
        }
        let make = |drop: &BTreeSet<u32>| {
            mutants(
                &files,
                &lib_root,
                &to_mutate,
                settings.mutants_per_fn as usize,
                config.rebuild.seed,
                drop,
            )
            .map_err(|e| anyhow::anyhow!("cannot make the mutants: {e}"))
        };
        let mut dropped: BTreeSet<u32> = BTreeSet::new();
        let mut plan = make(&dropped)?;
        let made = plan.mutants.clone();
        let mutant_dir = work.join("mutant");
        copy_crate(&original, &mutant_dir)?;
        write_plan(&plan, &mutant_dir)?;
        for target in &mut targets {
            // The copy has the original's names.
            target.rebuild_path = target.orig_path.clone();
            target.mutants = made
                .iter()
                .filter(|m| m.target == target.path)
                .map(|m| m.id)
                .collect();
        }

        let harness = work.join("harness");
        let dictionary = molde_extract::dictionary(&original)?;
        let spec = HarnessSpec {
            original: &original,
            rebuilds: vec![(COPY.to_owned(), original.as_path())],
            targets: targets.clone(),
            types: &report.types,
            renames: None,
            sizes: Sizes {
                max_collection_len: diff.max_collection_len,
                max_string_len: diff.max_string_len,
            },
            mutant: Some(&mutant_dir),
            dictionary: &dictionary,
        };
        generate(&spec, &harness)?;
        let pairs = (targets.len() + made.len()) as u32;
        let wall = BUILD_TIMEOUT * (MAX_REBUILDS as u32 + 1)
            + pair_limit(diff.cases_per_fn, diff.timeout_ms) * pairs;
        let (mut sandbox, _vendor) =
            sandbox(config.sandbox.backend, &harness, &work.join("vendor"), wall)?;
        println!(
            "building the calibration harness: {} functions, {} mutants",
            targets.len(),
            made.len()
        );
        // A mutant that does not compile is dropped, and the crate built again. The harness
        // keeps its entry, which turns on a switch that is no longer there: it is not run.
        let in_harness = harness.join("crates").join(MUTANT);
        for round in 0..=MAX_REBUILDS {
            let Some((errors, tail)) = build_locating(&mut sandbox)? else {
                break;
            };
            let found: BTreeSet<u32> = errors
                .iter()
                .filter_map(|e| {
                    let (_, text) = plan
                        .files
                        .iter()
                        .find(|(file, _)| in_mutant(&e.file, file))?;
                    mutant_at(text, e.line, e.column)
                })
                .filter(|id| !dropped.contains(id))
                .collect();
            if found.is_empty() || round == MAX_REBUILDS {
                anyhow::bail!("cannot build the calibration harness:\n{tail}");
            }
            dropped.extend(found);
            plan = make(&dropped)?;
            write_plan(&plan, &mutant_dir)?;
            write_plan(&plan, &in_harness)?;
            // The sandbox builds a copy of the harness.
            for (file, text) in &plan.files {
                let rel = format!(
                    "crates/{MUTANT}/{}",
                    file.to_string_lossy().replace('\\', "/")
                );
                sandbox
                    .write_file(&rel, text.as_bytes())
                    .with_context(|| format!("cannot write {rel} in the sandbox"))?;
            }
        }

        let mut runs: BTreeMap<String, TargetCalibration> = BTreeMap::new();
        for (index, target) in targets.iter().enumerate() {
            let mut pair = |rebuild: &str, first_only: bool| -> anyhow::Result<CheckRun> {
                let seed = pair_seed(config.rebuild.seed, &target.path, rebuild);
                let run = run_pair(
                    &mut sandbox,
                    PairArgs {
                        target: index,
                        rebuild,
                        cases: diff.cases_per_fn,
                        seed,
                        timeout_ms: diff.timeout_ms,
                        first_only,
                    },
                )?;
                Ok(check(seed, &run))
            };
            let identity = pair(COPY, false)?;
            let left_out = made
                .iter()
                .filter(|m| m.target == target.path && dropped.contains(&m.id))
                .count();
            let mut mutant_runs: Vec<MutantRun> = plan
                .mutants
                .iter()
                .filter(|m| m.target == target.path)
                .map(MutantRun::new)
                .collect();
            // A nondeterministic function's mutants would prove nothing.
            if identity.divergences == 0 {
                for mutant in &mut mutant_runs {
                    let run = pair(&mutant_id(mutant.id), true)?;
                    mutant.killed = match (&run.end, run.divergences) {
                        (_, 1..) => Some(true),
                        (molde_diff::End::Completed, 0) => Some(false),
                        _ => None,
                    };
                    mutant.run = Some(run);
                }
            }
            let verdict = verdict(&identity, &mutant_runs, settings.min_kill_rate);
            runs.insert(
                target.path.clone(),
                TargetCalibration {
                    path: target.path.clone(),
                    verdict,
                    identity: Some(identity),
                    mutants: mutant_runs,
                    dropped: left_out,
                },
            );
        }
        for p in &planned {
            out.targets.push(match p {
                Planned::Exercised(t) => runs.remove(&t.path).context("a target was not run")?,
                Planned::Skipped { path, reason } => TargetCalibration {
                    path: path.clone(),
                    verdict: Verdict::Skipped {
                        reason: reason.clone(),
                    },
                    identity: None,
                    mutants: Vec::new(),
                    dropped: 0,
                },
            });
        }
    } else {
        out.targets = planned
            .iter()
            .filter_map(|p| match p {
                Planned::Skipped { path, reason } => Some(TargetCalibration {
                    path: path.clone(),
                    verdict: Verdict::Skipped {
                        reason: reason.clone(),
                    },
                    identity: None,
                    mutants: Vec::new(),
                    dropped: 0,
                }),
                Planned::Exercised(_) => None,
            })
            .collect();
    }

    let json = serde_json::to_string_pretty(&out)?;
    std::fs::write(layout.calibration_json(), json + "\n")
        .with_context(|| format!("cannot write {}", layout.calibration_json().display()))?;
    summarize(&out);
    println!("results: {}", layout.calibration_json().display());
    let passed = out.passed();
    if !passed {
        eprintln!("calibration failed: the results of the functions above cannot be trusted");
    }
    Ok(passed)
}

/// Writes the mutant crate's changed files into a copy of the original.
fn write_plan(plan: &MutantPlan, dir: &Path) -> anyhow::Result<()> {
    for (file, text) in &plan.files {
        std::fs::write(dir.join(file), text)
            .with_context(|| format!("cannot write the mutant {}", dir.join(file).display()))?;
    }
    Ok(())
}

/// Whether `printed`, a file as cargo printed it, is the mutant crate's `file`.
fn in_mutant(printed: &str, file: &Path) -> bool {
    let printed = printed.replace('\\', "/");
    let file = file.to_string_lossy().replace('\\', "/");
    printed.ends_with(&format!("crates/{MUTANT}/{file}"))
}

fn check(seed: u64, run: &PairRun) -> CheckRun {
    CheckRun {
        seed,
        cases: run.cases,
        divergences: run.divergences.len(),
        input: run.divergences.first().map(|d| d.input.clone()),
        end: run.end.clone(),
    }
}

fn summarize(report: &CalibrationReport) {
    for target in &report.targets {
        let caught = || {
            let ran = target.mutants.iter().filter(|m| m.killed.is_some()).count();
            let killed = target
                .mutants
                .iter()
                .filter(|m| m.killed == Some(true))
                .count();
            let left_out = match target.dropped {
                0 => String::new(),
                n => format!(" ({n} more did not compile)"),
            };
            format!("caught {killed} of {ran} mutants{left_out}")
        };
        let line = match &target.verdict {
            Verdict::Skipped { reason } => format!("skipped: {reason}"),
            Verdict::Nondeterministic => {
                let input = target
                    .identity
                    .as_ref()
                    .and_then(|i| i.input.clone())
                    .unwrap_or_default();
                format!("nondeterministic: the original and a copy of it differ on {input}")
            }
            Verdict::Weak { kill_rate } => format!(
                "weak generator: {} ({:.0}%, below {:.0}%)",
                caught(),
                kill_rate * 100.0,
                report.min_kill_rate * 100.0
            ),
            Verdict::Unmeasured => "sensitivity unknown: no mutant could be made".to_owned(),
            Verdict::Calibrated { .. } => format!("calibrated: {}", caught()),
        };
        println!("{}: {line}", target.path);
        if matches!(
            target.verdict,
            Verdict::Weak { .. } | Verdict::Calibrated { .. }
        ) {
            for m in target.mutants.iter().filter(|m| m.killed == Some(false)) {
                println!("  survived: line {}, {}", m.line, m.change);
            }
            for m in target.mutants.iter().filter(|m| m.killed.is_none()) {
                let why = m.run.as_ref().map(describe_end).unwrap_or_default();
                println!("  not run to the end: line {}, {}{why}", m.line, m.change);
            }
        }
    }
}

fn describe_end(run: &CheckRun) -> String {
    let pair = PairRun {
        cases: run.cases,
        diverging: 0,
        hung: 0,
        divergences: Vec::new(),
        end: run.end.clone(),
    };
    format!(" ({})", describe(&pair))
}
