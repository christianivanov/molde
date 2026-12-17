//! `molde diff`: the differential harness between the original and every successful rebuild
//! (SPEC.md §5.4).

use anyhow::{Context, bail};
use molde_core::run::RebuildId;
use molde_diff::{
    BUILD_TIMEOUT, DIFF_SCHEMA_VERSION, DiffReport, DivergenceRecord, HarnessSpec, Normalize,
    PairArgs, PairResult, Planned, Sizes, TargetDiff, build, generate, pair_limit, pair_seed,
    run_pair,
};

use crate::harness::{
    clear, describe, ensure_original, exercised, extract_report, planned, sandbox,
};
use crate::runs::{load_config, open_run};

pub struct Options {
    pub run: Option<String>,
}

pub fn diff(options: &Options) -> anyhow::Result<()> {
    let (current, root) = load_config()?;
    let (layout, manifest) = open_run(&root, options.run.as_deref())?;
    let config = manifest.config.clone();
    // `[diff]` comes from molde.toml as it is now, not from the run: comparing again is cheap,
    // and a normalizer added after a run applies without new rebuilds. diff.json records what
    // was used.
    let diff = &current.diff;
    let rebuilds: Vec<RebuildId> = manifest.successful_rebuilds().map(|r| r.id).collect();
    if rebuilds.is_empty() {
        bail!(
            "run {} has no rebuild that passed its visible tests; run `molde rebuild` first",
            manifest.run_id
        );
    }
    let report = extract_report(&layout)?;
    let planned = planned(&report, diff);
    let results: Vec<TargetDiff> = planned
        .iter()
        .map(|p| match p {
            Planned::Exercised(target) => TargetDiff {
                path: target.path.clone(),
                skipped: None,
                normalize: target.normalize,
                pairs: Vec::new(),
            },
            Planned::Skipped { path, reason } => TargetDiff {
                path: path.clone(),
                skipped: Some(reason.clone()),
                normalize: Normalize::default(),
                pairs: Vec::new(),
            },
        })
        .collect();
    let slots: Vec<usize> = planned
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p, Planned::Exercised(_)))
        .map(|(slot, _)| slot)
        .collect();
    let targets: Vec<(usize, molde_diff::HarnessTarget)> =
        slots.into_iter().zip(exercised(&planned)).collect();
    let mut out = DiffReport {
        schema_version: DIFF_SCHEMA_VERSION,
        cases_per_fn: diff.cases_per_fn,
        timeout_ms: diff.timeout_ms,
        targets: results,
    };
    let mut records: Vec<DivergenceRecord> = Vec::new();

    if !targets.is_empty() {
        ensure_original(&layout, &manifest)?;
        let harness = layout.harness();
        clear(&harness)?;
        let rebuild_dirs: Vec<(String, std::path::PathBuf)> = rebuilds
            .iter()
            .map(|id| (id.to_string(), layout.rebuild(*id)))
            .collect();
        let original = layout.original();
        let dictionary = molde_extract::dictionary(&original)?;
        let spec = HarnessSpec {
            original: &original,
            rebuilds: rebuild_dirs
                .iter()
                .map(|(id, dir)| (id.clone(), dir.as_path()))
                .collect(),
            targets: targets.iter().map(|(_, t)| t.clone()).collect(),
            types: &report.types,
            renames: report.renames.as_ref(),
            sizes: Sizes {
                max_collection_len: diff.max_collection_len,
                max_string_len: diff.max_string_len,
            },
            mutant: None,
            dictionary: &dictionary,
        };
        generate(&spec, &harness)?;

        let pairs = (targets.len() * rebuilds.len()) as u32;
        let wall = BUILD_TIMEOUT + pair_limit(diff.cases_per_fn, diff.timeout_ms) * pairs;
        // The vendor volume is kept alive until the sandbox is gone.
        let (mut sandbox, _vendor) = sandbox(
            config.sandbox.backend,
            &harness,
            &layout.root().join("harness-vendor"),
            wall,
        )?;
        println!(
            "building the harness: {} functions x {} rebuilds",
            targets.len(),
            rebuilds.len()
        );
        build(&mut sandbox).context("cannot build the harness")?;

        for (index, (slot, target)) in targets.iter().enumerate() {
            for id in &rebuilds {
                let rebuild = id.to_string();
                let seed = pair_seed(config.rebuild.seed, &target.path, &rebuild);
                let run = run_pair(
                    &mut sandbox,
                    PairArgs {
                        target: index,
                        rebuild: &rebuild,
                        cases: diff.cases_per_fn,
                        seed,
                        timeout_ms: diff.timeout_ms,
                        first_only: false,
                    },
                )?;
                println!("{} {rebuild}: {}", target.path, describe(&run));
                out.targets[*slot]
                    .pairs
                    .push(PairResult::new(rebuild.clone(), seed, &run));
                records.extend(
                    run.divergences
                        .into_iter()
                        .map(|divergence| DivergenceRecord {
                            function: target.path.clone(),
                            rebuild: rebuild.clone(),
                            seed,
                            divergence,
                        }),
                );
            }
        }
    }

    let json = serde_json::to_string_pretty(&out)?;
    std::fs::write(layout.diff_json(), json + "\n")
        .with_context(|| format!("cannot write {}", layout.diff_json().display()))?;
    let mut lines = String::new();
    for record in &records {
        lines.push_str(&serde_json::to_string(record)?);
        lines.push('\n');
    }
    std::fs::write(layout.divergences(), lines)
        .with_context(|| format!("cannot write {}", layout.divergences().display()))?;
    summarize(&out);
    println!(
        "results: {}, {}",
        layout.diff_json().display(),
        layout.divergences().display()
    );
    Ok(())
}

fn summarize(report: &DiffReport) {
    for target in &report.targets {
        match &target.skipped {
            Some(reason) => println!("{}: skipped: {reason}", target.path),
            None => {
                let diverged = target.pairs.iter().filter(|p| p.diverged()).count();
                println!(
                    "{}: {diverged} of {} rebuilds diverge",
                    target.path,
                    target.pairs.len()
                );
            }
        }
    }
}
