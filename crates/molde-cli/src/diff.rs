//! `molde diff`: the differential harness between the original and every successful rebuild
//! (SPEC.md §5.4).

use anyhow::{Context, bail};
use std::collections::BTreeSet;

use molde_core::config::{NormalizeConfig, SandboxBackend};
use molde_core::run::RebuildId;
use molde_diff::{
    BUILD_TIMEOUT, DIFF_SCHEMA_VERSION, DiffReport, DivergenceRecord, End, HarnessSpec, Normalize,
    Observation, PairArgs, PairResult, PairRun, Planned, Sizes, TargetDiff, build,
    fetch_dependencies, generate, pair_limit, pair_seed, plan, run_pair,
};
use molde_extract::{ExtractReport, original_crate};
use molde_sandbox::{
    Docker, Limits, Network, Sandbox, SandboxImage, SandboxSpec, VendorVolume, host_rust_version,
    vendor_dependencies,
};

use crate::runs::{load_config, open_run};

/// The harness's form of a `[diff.normalize]` entry.
fn normalize(config: &NormalizeConfig) -> Normalize {
    Normalize {
        float_ulps: config.float_ulps,
        float_epsilon: config.float_epsilon,
        unordered: config.unordered,
        err_variant_only: config.err_variant_only,
        compare_panic_messages: config.compare_panic_messages,
    }
}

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
    let report: ExtractReport = serde_json::from_str(
        &std::fs::read_to_string(layout.extract_json()).context("cannot read extract.json")?,
    )
    .context("cannot parse extract.json")?;

    let mut targets = Vec::new();
    let mut results = Vec::new();
    let mut unused: BTreeSet<&String> = diff.normalize.keys().collect();
    for planned in plan(&report) {
        match planned {
            Planned::Exercised(mut target) => {
                // Named by the path where it is defined or by the one users write.
                let key = [&target.path, &target.orig_path]
                    .into_iter()
                    .find(|p| diff.normalize.contains_key(*p))
                    .cloned();
                if let Some(key) = key {
                    unused.remove(&key);
                    target.normalize = normalize(&diff.normalize[&key]);
                }
                results.push(TargetDiff {
                    path: target.path.clone(),
                    skipped: None,
                    normalize: target.normalize,
                    pairs: Vec::new(),
                });
                targets.push((results.len() - 1, target));
            }
            Planned::Skipped { path, reason } => results.push(TargetDiff {
                path,
                skipped: Some(reason),
                normalize: Normalize::default(),
                pairs: Vec::new(),
            }),
        }
    }
    for path in unused {
        eprintln!(
            "warning: [diff.normalize.\"{path}\"] names no function that the harness exercises"
        );
    }
    let mut out = DiffReport {
        schema_version: DIFF_SCHEMA_VERSION,
        cases_per_fn: diff.cases_per_fn,
        timeout_ms: diff.timeout_ms,
        targets: results,
    };
    let mut records: Vec<DivergenceRecord> = Vec::new();

    if !targets.is_empty() {
        if !layout.original().exists() {
            eprintln!(
                "warning: run {} has no copy of the original; using the target as it is now",
                manifest.run_id
            );
            original_crate(&manifest.target.path, &layout.original())?;
        }
        let harness = layout.harness();
        if harness.exists() {
            std::fs::remove_dir_all(&harness)
                .with_context(|| format!("cannot remove {}", harness.display()))?;
        }
        let rebuild_dirs: Vec<(String, std::path::PathBuf)> = rebuilds
            .iter()
            .map(|id| (id.to_string(), layout.rebuild(*id)))
            .collect();
        let original = layout.original();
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
        };
        generate(&spec, &harness)?;

        let pairs = (targets.len() * rebuilds.len()) as u32;
        let wall = BUILD_TIMEOUT + pair_limit(diff.cases_per_fn, diff.timeout_ms) * pairs;
        // Kept alive until the sandbox is gone.
        let mut _vendor = None;
        let mut sandbox = match config.sandbox.backend {
            SandboxBackend::Docker => {
                let docker = Docker::new();
                docker.check()?;
                let image = SandboxImage::ensure(&docker, &host_rust_version()?)?;
                let vendor_dir = layout.root().join("harness-vendor");
                if vendor_dir.exists() {
                    std::fs::remove_dir_all(&vendor_dir)?;
                }
                // Writes the harness's Cargo.lock: the only step that uses the network.
                let deps = vendor_dependencies(&harness, &vendor_dir)?;
                let vendor = VendorVolume::create(&docker, &image, &deps)?;
                let spec = SandboxSpec {
                    image: &image,
                    vendor: Some(&vendor),
                    network: Network::None,
                    limits: Limits::default(),
                    wall,
                };
                let sandbox = Sandbox::docker(&docker, &spec, &harness)?;
                _vendor = Some(vendor);
                sandbox
            }
            SandboxBackend::None => {
                eprintln!(
                    "warning: sandbox backend \"none\": the rebuilds' code runs on this machine, \
                     without isolation"
                );
                fetch_dependencies(&harness)?;
                Sandbox::local(&harness, Limits::default(), wall)?
            }
            SandboxBackend::Bwrap => bail!("the bwrap sandbox backend is not implemented yet"),
        };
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

fn describe(run: &PairRun) -> String {
    let found = match run.divergences.as_slice() {
        [] => format!("agrees on {} cases", run.cases),
        [only] => format!("diverges on {} ({})", only.input, shown(&only.rebuilt)),
        [first, rest @ ..] => format!(
            "diverges on {} ({}) and {} more",
            first.input,
            shown(&first.rebuilt),
            rest.len()
        ),
    };
    match &run.end {
        End::Completed => found,
        End::Crash {
            side: molde_diff::Side::Orig,
            input,
            ..
        } => format!("{found}; the original crashed on {input}"),
        End::Crash { .. } => format!("{found}; the process died there"),
        End::Aborted { reason } => format!("{found}; not run to the end: {reason}"),
    }
}

/// What the rebuild did, in a few words.
fn shown(observation: &Observation) -> String {
    match observation {
        Observation::Value(v) => format!("returns {v}"),
        Observation::Panic(_) => "panics".into(),
        Observation::Timeout => "hangs".into(),
        Observation::Crash(_) => "crashes".into(),
    }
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
