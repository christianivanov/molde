//! `molde classify`: overfit detection, then the gaps (SPEC.md §5.5).
//!
//! For each successful rebuild: the literal heuristic on its source, and its hidden tests, put
//! back and run in an offline execution sandbox. The results go to `overfit.json`.
//! Then, from what `molde diff` left, the divergent inputs are classified and clustered into
//! `gaps.json` ([`crate::gaps`]).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use molde_classify::{
    HiddenCheck, HiddenOutcome, HiddenResult, MIN_HARDCODED_LITERALS, OVERFIT_SCHEMA_VERSION,
    OverfitReport, RebuildOverfit, TargetRef, assemble, expected, find_hardcoding, hidden_results,
    lib_root, parse_test_output, rebuild_targets, tested_functions, visible_test_literals,
};
use molde_core::config::SandboxBackend;
use molde_core::run::{RebuildId, RunLayout};
use molde_extract::{HIDDEN_MANIFEST, HiddenManifest};
use molde_sandbox::{
    Docker, ExecOutput, ExecStatus, Limits, Network, Sandbox, SandboxImage, SandboxSpec,
    VendorVolume, host_rust_version, vendor_dependencies,
};

use crate::harness::{clear, extract_report};
use crate::runs::{load_config, open_run};

/// The longest building, then running, the tests of one rebuild may take.
const TEST_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Options {
    pub run: Option<String>,
}

pub fn classify(options: &Options) -> anyhow::Result<()> {
    let (current, root) = load_config()?;
    let (layout, manifest) = open_run(&root, options.run.as_deref())?;
    let rebuilds: Vec<RebuildId> = manifest.successful_rebuilds().map(|r| r.id).collect();
    if rebuilds.is_empty() {
        bail!(
            "run {} has no rebuild that passed its visible tests; run `molde rebuild` first",
            manifest.run_id
        );
    }
    let report = extract_report(&layout)?;
    let hidden_path = layout.hidden_tests().join(HIDDEN_MANIFEST);
    let hidden: HiddenManifest = serde_json::from_str(
        &std::fs::read_to_string(&hidden_path)
            .with_context(|| format!("cannot read {}", hidden_path.display()))?,
    )
    .with_context(|| format!("cannot parse {}", hidden_path.display()))?;
    let targets = rebuild_targets(&report);
    let literals = visible_test_literals(&layout.blank())?;

    crate::propose::discard(&layout)?;
    let checks = layout.overfit();
    clear(&checks)?;
    let maker = if hidden.tests.is_empty() {
        None
    } else {
        Some(Maker::new(manifest.config.sandbox.backend, &layout)?)
    };
    let mut entries = Vec::new();
    for id in &rebuilds {
        let dir = layout.rebuild(*id);
        let hardcoded = find_hardcoding(&dir, &targets, &literals)
            .with_context(|| format!("cannot read rebuild {id}"))?;
        let check = match &maker {
            None => HiddenCheck::NoHiddenTests,
            Some(maker) => {
                let work = checks.join(id.to_string());
                assemble(&dir, &hidden, &work)?;
                run_hidden(maker, &work, &hidden, &targets)
                    .with_context(|| format!("cannot run the hidden tests of rebuild {id}"))?
            }
        };
        let entry = RebuildOverfit::new(id.to_string(), check, hardcoded);
        println!("{id}: {}", describe(&entry));
        entries.push(entry);
    }
    warn_about_suspect_tests(&entries);

    let out = OverfitReport {
        schema_version: OVERFIT_SCHEMA_VERSION,
        hidden_tests: hidden.tests.len(),
        min_hardcoded_literals: MIN_HARDCODED_LITERALS,
        rebuilds: entries,
    };
    let overfit = out
        .rebuilds
        .iter()
        .filter(|r| !r.overfit.is_empty())
        .count();
    std::fs::write(
        layout.overfit_json(),
        serde_json::to_string_pretty(&out)? + "\n",
    )
    .with_context(|| format!("cannot write {}", layout.overfit_json().display()))?;
    println!(
        "{overfit} of {} rebuilds overfit; results in {}",
        out.rebuilds.len(),
        layout.overfit_json().display()
    );
    crate::gaps::gaps(
        &layout,
        &report,
        &rebuilds,
        &out,
        current.classify.consensus_k,
    )
}

/// Makes the execution sandboxes that the hidden tests and the proposed ones run in: no network,
/// no agent.
pub enum Maker {
    Docker {
        docker: Docker,
        image: SandboxImage,
        vendor: VendorVolume,
    },
    Local,
}

impl Maker {
    pub fn new(backend: SandboxBackend, layout: &RunLayout) -> anyhow::Result<Self> {
        match backend {
            SandboxBackend::Docker => {
                let docker = Docker::new();
                docker.check()?;
                let image = SandboxImage::ensure(&docker, &host_rust_version()?)?;
                // The rebuilds have the blank crate's dependencies.
                let vendor_dir = layout.root().join("overfit-vendor");
                clear(&vendor_dir)?;
                let deps = vendor_dependencies(&layout.blank(), &vendor_dir)?;
                let vendor = VendorVolume::create(&docker, &image, &deps)?;
                Ok(Maker::Docker {
                    docker,
                    image,
                    vendor,
                })
            }
            SandboxBackend::None => {
                eprintln!(
                    "warning: sandbox backend \"none\": the rebuilds' code runs on this machine, \
                     without isolation"
                );
                Ok(Maker::Local)
            }
            SandboxBackend::Bwrap => bail!("the bwrap sandbox backend is not implemented yet"),
        }
    }

    pub fn sandbox(&self, workspace: &Path) -> anyhow::Result<Sandbox> {
        let wall = TEST_TIMEOUT * 2;
        Ok(match self {
            Maker::Docker {
                docker,
                image,
                vendor,
            } => {
                let spec = SandboxSpec {
                    image,
                    vendor: Some(vendor),
                    network: Network::None,
                    limits: Limits::default(),
                    wall,
                };
                Sandbox::docker(docker, &spec, workspace)?
            }
            Maker::Local => Sandbox::local(workspace, Limits::default(), wall)?,
        })
    }
}

/// Builds and runs the tests of `work`, a rebuild with its hidden tests put back.
fn run_hidden(
    maker: &Maker,
    work: &Path,
    hidden: &HiddenManifest,
    targets: &[TargetRef],
) -> anyhow::Result<HiddenCheck> {
    let mut sandbox = maker.sandbox(work)?;
    let build = sandbox.exec(
        &["cargo", "test", "--no-run", "--quiet"],
        None,
        TEST_TIMEOUT,
    )?;
    if !build.success() {
        return Ok(HiddenCheck::DidNotCompile {
            summary: errors(&build),
        });
    }
    // Stderr into stdout: each result after the `Running` line of its binary.
    let run = sandbox.exec(
        &["sh", "-c", "cargo test --no-fail-fast 2>&1"],
        None,
        TEST_TIMEOUT,
    )?;
    let timed_out = matches!(run.status, ExecStatus::TimedOut | ExecStatus::Expired);
    let lines = parse_test_output(&run.stdout.text());
    let root = lib_root(work);
    let expected: Vec<_> = hidden.tests.iter().map(|t| expected(t, &root)).collect();
    let outcomes = hidden_results(&expected, &lines, timed_out);
    let results = hidden
        .tests
        .iter()
        .zip(outcomes)
        .map(|(test, outcome)| HiddenResult {
            id: test.id.clone(),
            outcome,
            functions: tested_functions(test, targets),
        })
        .collect();
    Ok(HiddenCheck::Ran { timed_out, results })
}

/// Cargo's error lines, at most 20.
fn errors(output: &ExecOutput) -> String {
    let text = format!("{}\n{}", output.stdout.text(), output.stderr.text());
    let mut lines: Vec<&str> = text.lines().filter(|l| l.starts_with("error")).collect();
    lines.dedup();
    lines.truncate(20);
    let mut summary = lines.join("\n");
    if matches!(output.status, ExecStatus::TimedOut | ExecStatus::Expired) {
        summary.push_str("\n(timed out)");
    }
    summary.trim().to_owned()
}

/// What the checks found in a rebuild, in a few words.
fn describe(entry: &RebuildOverfit) -> String {
    let mut found = Vec::new();
    for h in &entry.hardcoded {
        let literals: Vec<&str> = h.literals.iter().map(|l| l.literal.as_str()).collect();
        found.push(format!(
            "{} compares its input with {} literals of the visible tests ({})",
            h.function,
            literals.len(),
            literals.join(", ")
        ));
    }
    let failed = entry.failed();
    if !failed.is_empty() {
        let ids: Vec<&str> = failed.iter().map(|r| r.id.as_str()).collect();
        found.push(format!("fails hidden tests {}", ids.join(", ")));
    }
    let hidden = match &entry.hidden {
        HiddenCheck::NoHiddenTests => "no hidden tests".to_owned(),
        HiddenCheck::DidNotCompile { .. } => {
            "the hidden tests do not compile against it, so they say nothing".to_owned()
        }
        HiddenCheck::Ran { results, timed_out } => {
            let passed = results.iter().filter(|r| !r.outcome.is_failure()).count();
            let mut text = format!("{passed} of {} hidden tests pass", results.len());
            if *timed_out {
                text.push_str(" (the run timed out)");
            }
            text
        }
    };
    if entry.overfit.is_empty() {
        format!("no sign of overfit ({hidden})")
    } else {
        format!(
            "overfits {}: {} ({hidden})",
            entry.overfit.join(", "),
            found.join("; ")
        )
    }
}

/// A hidden test that every rebuild fails, or that no output shows, may be the check's fault
/// rather than the rebuilds': say so.
fn warn_about_suspect_tests(entries: &[RebuildOverfit]) {
    let not_compiled = entries
        .iter()
        .filter(|e| matches!(e.hidden, HiddenCheck::DidNotCompile { .. }))
        .count();
    if not_compiled > 0 && not_compiled == entries.len() {
        eprintln!(
            "warning: the hidden tests compile against no rebuild: \
             check that they compile against the original"
        );
    }
    let mut failed: BTreeMap<&str, usize> = BTreeMap::new();
    let mut missing: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ran = 0;
    for entry in entries {
        if let HiddenCheck::Ran { results, .. } = &entry.hidden {
            ran += 1;
            for r in results {
                if r.outcome.is_failure() {
                    *failed.entry(&r.id).or_default() += 1;
                } else if r.outcome == HiddenOutcome::NotFound {
                    *missing.entry(&r.id).or_default() += 1;
                }
            }
        }
    }
    if ran >= 2 {
        for (id, count) in failed {
            if count == ran {
                eprintln!(
                    "warning: every rebuild fails hidden test {id}: \
                     check that it passes on the original"
                );
            }
        }
    }
    for (id, count) in missing {
        eprintln!("warning: hidden test {id} is missing from the test output of {count} rebuilds");
    }
}
