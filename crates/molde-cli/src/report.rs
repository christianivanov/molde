//! `molde report`: `report.json` and `report.md`, from what the other steps left in the run
//! (SPEC.md §5.7, §6). Nothing runs here.

use std::path::Path;

use anyhow::{Context, bail};
use molde_classify::{GAPS_SCHEMA_VERSION, GapsReport, OVERFIT_SCHEMA_VERSION, OverfitReport};
use molde_core::run::RunLayout;
use molde_diff::{CALIBRATION_SCHEMA_VERSION, CalibrationReport};
use molde_propose::{PROPOSALS_SCHEMA_VERSION, ProposalsReport};
use molde_report::{Inputs, Report, markdown, terminal};
use serde::de::DeserializeOwned;

use crate::ReportFormat;
use crate::gaps::diff_report;
use crate::harness::extract_report;
use crate::runs::{load_config, open_run};

pub struct Options {
    pub run: Option<String>,
    /// Print this document instead of the summary.
    pub format: Option<ReportFormat>,
}

pub fn report(options: &Options) -> anyhow::Result<()> {
    let (_, root) = load_config()?;
    let (layout, manifest) = open_run(&root, options.run.as_deref())?;
    let extract = extract_report(&layout)?;
    let Some(diff) = diff_report(&layout)? else {
        bail!(
            "run {} was not compared yet; run `molde diff`, then `molde classify`",
            manifest.run_id
        );
    };
    let classify = "molde classify";
    let gaps: Option<GapsReport> = read(&layout.gaps(), GAPS_SCHEMA_VERSION, classify)?;
    let overfit: Option<OverfitReport> =
        read(&layout.overfit_json(), OVERFIT_SCHEMA_VERSION, classify)?;
    let (Some(gaps), Some(overfit)) = (gaps, overfit) else {
        bail!(
            "run {} was not classified since its last `molde diff`; run `molde classify`",
            manifest.run_id
        );
    };
    let calibration: Option<CalibrationReport> = read(
        &layout.calibration_json(),
        CALIBRATION_SCHEMA_VERSION,
        "molde calibrate",
    )?;
    let proposals: Option<ProposalsReport> = read(
        &layout.proposals_json(),
        PROPOSALS_SCHEMA_VERSION,
        "molde propose",
    )?;
    let report = Report::new(&Inputs {
        run: &manifest,
        extract: &extract,
        diff: &diff,
        overfit: &overfit,
        gaps: &gaps,
        calibration: calibration.as_ref(),
        proposals: proposals.as_ref(),
    })
    .context("the run's files do not go together; run `molde diff` and `molde classify` again")?;

    let json = serde_json::to_string_pretty(&report)? + "\n";
    let text = markdown(&report);
    for (path, contents) in [(layout.report_json(), &json), (layout.report_md(), &text)] {
        std::fs::write(&path, contents)
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    match options.format {
        Some(ReportFormat::Json) => print!("{json}"),
        Some(ReportFormat::Md) => print!("{text}"),
        None => {
            print!("{}", terminal(&report));
            println!(
                "\nreport: {}, {}",
                layout.report_md().display(),
                layout.report_json().display()
            );
        }
    }
    Ok(())
}

/// Removes the run's report, made from results about to be replaced.
pub fn discard(layout: &RunLayout) -> anyhow::Result<()> {
    for path in [layout.report_json(), layout.report_md()] {
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    Ok(())
}

/// The document at `path`, if `command` wrote it, checked against the schema `version` this
/// molde reads.
pub fn read<T: DeserializeOwned>(
    path: &Path,
    version: u32,
    command: &str,
) -> anyhow::Result<Option<T>> {
    if !path.exists() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let parse = || format!("cannot parse {}", path.display());
    let value: serde_json::Value = serde_json::from_str(&text).with_context(parse)?;
    if value["schema_version"] != version {
        bail!(
            "{} is from another version of molde; run `{command}` again",
            path.display()
        );
    }
    serde_json::from_value(value).map(Some).with_context(parse)
}
