//! The second half of `molde classify`: `gaps.json`, from what `molde diff` left in the run
//! (SPEC.md §5.5). Nothing runs here, so classifying again with another `consensus_k` is cheap.

use anyhow::{Context, bail};
use molde_classify::{Feature, Function, FunctionGaps, Gap, GapKind, OverfitReport, classify};
use molde_core::config::ConsensusK;
use molde_core::run::{RebuildId, RunLayout};
use molde_diff::{DIFF_SCHEMA_VERSION, DiffReport, EvaluationRecord};
use molde_extract::{ExtractReport, Ty};

use crate::harness::shown;

/// The longest input or value shown on the terminal, in characters.
const MAX_SHOWN: usize = 80;

pub fn gaps(
    layout: &RunLayout,
    report: &ExtractReport,
    rebuilds: &[RebuildId],
    overfit: &OverfitReport,
    consensus: ConsensusK,
) -> anyhow::Result<()> {
    let Some(diff) = diff_report(layout)? else {
        println!("no gaps yet: run `molde diff`, then `molde classify` again");
        return Ok(());
    };
    let evaluations = evaluations(layout)?;
    let rebuilds: Vec<String> = rebuilds.iter().map(RebuildId::to_string).collect();
    let mut inputs: Vec<(&str, Vec<&Ty>)> = Vec::new();
    for target in diff.targets.iter().filter(|t| t.skipped.is_none()) {
        if !target.pairs.iter().map(|p| &p.rebuild).eq(&rebuilds) {
            bail!("the run's rebuilds changed since `molde diff`; run it again");
        }
        let signature = report
            .targets
            .iter()
            .find(|t| t.path == target.path)
            .and_then(|t| t.signature.as_ref())
            .with_context(|| format!("extract.json has no signature for {}", target.path))?;
        inputs.push((
            &target.path,
            signature.inputs.iter().map(|p| &p.ty).collect(),
        ));
    }
    let functions: Vec<Function<'_>> = inputs
        .iter()
        .map(|(path, inputs)| Function {
            path,
            inputs,
            rebuilds: &rebuilds,
        })
        .collect();
    let out = classify(&functions, &report.types, &evaluations, overfit, consensus);
    std::fs::write(layout.gaps(), serde_json::to_string_pretty(&out)? + "\n")
        .with_context(|| format!("cannot write {}", layout.gaps().display()))?;
    for function in &out.functions {
        print(function);
    }
    println!("gaps in {}", layout.gaps().display());
    Ok(())
}

/// The run's `diff.json`, if `molde diff` ran.
fn diff_report(layout: &RunLayout) -> anyhow::Result<Option<DiffReport>> {
    let path = layout.diff_json();
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let report: DiffReport =
        serde_json::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    if report.schema_version != DIFF_SCHEMA_VERSION {
        bail!("diff.json is from another version of molde; run `molde diff` again");
    }
    Ok(Some(report))
}

fn evaluations(layout: &RunLayout) -> anyhow::Result<Vec<EvaluationRecord>> {
    let path = layout.evaluations();
    std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .lines()
        .map(|line| {
            serde_json::from_str(line).with_context(|| format!("cannot parse {}", path.display()))
        })
        .collect()
}

fn print(function: &FunctionGaps) {
    let count = |kind| function.gaps.iter().filter(|g| g.kind == kind).count();
    let mut line = format!("{}: ", function.function);
    if function.gaps.is_empty() {
        line.push_str("no gaps");
    } else {
        line.push_str(&format!(
            "{} (surprise: {}, ambiguity: {}, isolated: {})",
            plural(function.gaps.len(), "gap"),
            count(GapKind::Surprise),
            count(GapKind::Ambiguity),
            count(GapKind::Isolated)
        ));
    }
    let aside = function.set_aside;
    for (n, why) in [
        (aside.overfit_only, "only on overfit rebuilds"),
        (aside.not_reproduced, "not reproduced"),
        (aside.not_evaluated, "not evaluated"),
    ] {
        if n > 0 {
            line.push_str(&format!("; {} set aside: {why}", plural(n, "input")));
        }
    }
    println!("{line}");
    for gap in &function.gaps {
        println!("  {}", describe(gap));
    }
    let n = function.rebuilds.len();
    if !function.gaps.is_empty() && n < function.consensus_k as usize {
        println!(
            "  no surprise can be told with {} (consensus needs {})",
            plural(n, "rebuild"),
            function.consensus_k
        );
    }
}

fn describe(gap: &Gap) -> String {
    let kind = match gap.kind {
        GapKind::Surprise => "surprise",
        GapKind::Ambiguity => "ambiguity",
        GapKind::Isolated => "isolated",
    };
    let shape: Vec<&str> = gap.shape.iter().map(|f| feature(*f)).collect();
    let mut text = format!("{} {kind}", gap.id);
    if !shape.is_empty() {
        text.push_str(&format!(" [{}]", shape.join(", ")));
    }
    text.push_str(&format!(
        " on {}: the original {}",
        cut(&gap.input),
        cut(&shown(&gap.original))
    ));
    for behavior in &gap.behaviors {
        let who = behavior.rebuilds.join(", ");
        if behavior.as_original {
            text.push_str(&format!("; {who}: the same"));
        } else {
            text.push_str(&format!("; {who}: {}", cut(&shown(&behavior.did))));
        }
    }
    if gap.inputs.len() > 1 {
        text.push_str(&format!(" (+{})", plural(gap.inputs.len() - 1, "input")));
    }
    text
}

fn feature(feature: Feature) -> &'static str {
    match feature {
        Feature::Empty => "empty",
        Feature::Negative => "negative",
        Feature::NonAscii => "non-ASCII",
        Feature::Boundary => "boundary value",
        Feature::Infinite => "infinite",
        Feature::Nan => "NaN",
    }
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `text`, cut to what fits on a line.
fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_SHOWN {
        return text.to_owned();
    }
    text.chars().take(MAX_SHOWN - 1).chain(['…']).collect()
}
