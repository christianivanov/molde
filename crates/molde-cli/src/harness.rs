//! What `molde diff` and `molde calibrate` share: the targets the harness exercises, with their
//! normalizers, and the sandbox it runs in.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use molde_core::config::{DiffConfig, NormalizeConfig, SandboxBackend};
use molde_core::run::{RunLayout, RunManifest};
use molde_diff::{
    End, HarnessTarget, Normalize, Observation, PairRun, Planned, Side, fetch_dependencies, plan,
};
use molde_extract::{ExtractReport, original_crate};
use molde_sandbox::{
    Docker, Limits, Network, Sandbox, SandboxImage, SandboxSpec, VendorVolume, host_rust_version,
    vendor_dependencies,
};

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

/// `extract.json`'s targets, in its order: exercised, with the normalizers `diff` gives them, or
/// skipped with the reason. Warns about normalizers that name no exercised function.
pub fn planned(report: &ExtractReport, diff: &DiffConfig) -> Vec<Planned> {
    let mut unused: BTreeSet<&String> = diff.normalize.keys().collect();
    let planned = plan(report)
        .into_iter()
        .map(|planned| match planned {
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
                Planned::Exercised(target)
            }
            skipped => skipped,
        })
        .collect();
    for path in unused {
        eprintln!(
            "warning: [diff.normalize.\"{path}\"] names no function that the harness exercises"
        );
    }
    planned
}

/// The exercised targets of `planned`.
pub fn exercised(planned: &[Planned]) -> Vec<HarnessTarget> {
    planned
        .iter()
        .filter_map(|p| match p {
            Planned::Exercised(t) => Some(t.clone()),
            Planned::Skipped { .. } => None,
        })
        .collect()
}

/// Reads the run's `extract.json`.
pub fn extract_report(layout: &RunLayout) -> anyhow::Result<ExtractReport> {
    serde_json::from_str(
        &std::fs::read_to_string(layout.extract_json()).context("cannot read extract.json")?,
    )
    .context("cannot parse extract.json")
}

/// Makes sure the run has its copy of the original, made from the target as it is now if not.
pub fn ensure_original(layout: &RunLayout, manifest: &RunManifest) -> anyhow::Result<()> {
    if !layout.original().exists() {
        eprintln!(
            "warning: run {} has no copy of the original; using the target as it is now",
            manifest.run_id
        );
        original_crate(&manifest.target.path, &layout.original())?;
    }
    Ok(())
}

/// Removes `dir` if it exists.
pub fn clear(dir: &Path) -> anyhow::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).with_context(|| format!("cannot remove {}", dir.display()))?;
    }
    Ok(())
}

/// A sandbox whose workspace is the harness directory `harness`, alive for `wall`. With Docker,
/// the harness's dependencies are vendored into `vendor_dir` first: the volume returned must
/// outlive the sandbox.
pub fn sandbox(
    backend: SandboxBackend,
    harness: &Path,
    vendor_dir: &Path,
    wall: Duration,
) -> anyhow::Result<(Sandbox, Option<VendorVolume>)> {
    match backend {
        SandboxBackend::Docker => {
            let docker = Docker::new();
            docker.check()?;
            let image = SandboxImage::ensure(&docker, &host_rust_version()?)?;
            clear(vendor_dir)?;
            // Writes the harness's Cargo.lock: the only step that uses the network.
            let deps = vendor_dependencies(harness, vendor_dir)?;
            let vendor = VendorVolume::create(&docker, &image, &deps)?;
            let spec = SandboxSpec {
                image: &image,
                vendor: Some(&vendor),
                network: Network::None,
                limits: Limits::default(),
                wall,
            };
            let sandbox = Sandbox::docker(&docker, &spec, harness)?;
            Ok((sandbox, Some(vendor)))
        }
        SandboxBackend::None => {
            eprintln!(
                "warning: sandbox backend \"none\": the code under test runs on this machine, \
                 without isolation"
            );
            fetch_dependencies(harness)?;
            Ok((Sandbox::local(harness, Limits::default(), wall)?, None))
        }
        SandboxBackend::Bwrap => bail!("the bwrap sandbox backend is not implemented yet"),
    }
}

/// What a pair found, in a few words.
pub fn describe(run: &PairRun) -> String {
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
            side: Side::Orig,
            input,
            ..
        } => format!("{found}; the original crashed on {input}"),
        End::Crash { .. } => format!("{found}; the process died there"),
        End::Aborted { reason } => format!("{found}; not run to the end: {reason}"),
    }
}

/// What the other side did, in a few words.
fn shown(observation: &Observation) -> String {
    match observation {
        Observation::Value(v) => format!("returns {v}"),
        Observation::Panic(_) => "panics".into(),
        Observation::Timeout => "hangs".into(),
        Observation::Crash(_) => "crashes".into(),
    }
}
