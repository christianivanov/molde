//! `molde extract`: a new run with the blank crate and the hidden tests (SPEC.md §5.1).

use anyhow::{Context, bail};
use molde_core::run::{RunLayout, RunManifest, TargetInfo, Toolchain};
use molde_extract::{BlankOptions, ExtractReport, blank_crate, original_crate};
use time::OffsetDateTime;

use crate::runs::{crate_name, git_commit, load_config, version_of};

pub fn extract() -> anyhow::Result<()> {
    let (config, root) = load_config()?;
    let target = TargetInfo {
        crate_name: crate_name(&root)?,
        path: root.clone(),
        git_commit: git_commit(&root),
    };
    let mut manifest = RunManifest::new(OffsetDateTime::now_utc(), target, config.clone());
    manifest.toolchain = Toolchain {
        rustc: version_of("rustc"),
        cargo: version_of("cargo"),
    };
    let layout = RunLayout::new(&root, &manifest.run_id);
    if layout.root().exists() {
        bail!(
            "run {} already exists; wait a second and retry",
            manifest.run_id
        );
    }

    let options = BlankOptions::from_config(&config)?;
    let blank = blank_crate(&root, &layout.blank(), &layout.hidden_tests(), &options)?;
    original_crate(&root, &layout.original())?;
    let report = ExtractReport::new(&blank);
    let json = serde_json::to_string_pretty(&report)?;
    std::fs::write(layout.extract_json(), json + "\n")
        .with_context(|| format!("cannot write {}", layout.extract_json().display()))?;
    manifest.write(&layout.run_json())?;

    let eligible = report.targets.iter().filter(|t| t.eligible()).count();
    let hidden = report.tests.iter().filter(|t| t.hidden).count();
    println!(
        "run {}: {} target functions ({eligible} eligible), {} tests ({hidden} hidden)",
        manifest.run_id,
        report.targets.len(),
        report.tests.len(),
    );
    println!("blank crate: {}", layout.blank().display());
    Ok(())
}
