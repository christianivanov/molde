//! `report.md`: the report for people (SPEC.md §5.7).

use std::fmt::Write as _;

use molde_classify::{Feature, Gap};
use molde_diff::{Normalize, Verdict};
use molde_propose::{Proposal, Verdict as Check};

use crate::model::{FunctionReport, LeftOut, Metrics, Report, Status};
use crate::{cut, percent, plural};

/// The most gaps shown in full; `report.json` has them all.
const MAX_GAPS: usize = 20;
/// The longest input or value shown, in characters.
const MAX_SHOWN: usize = 160;

/// Renders `report` as Markdown.
pub fn markdown(report: &Report) -> String {
    let mut out = String::new();
    // Writing to a string cannot fail.
    let _ = write(report, &mut out);
    out
}

fn write(report: &Report, out: &mut String) -> std::fmt::Result {
    writeln!(out, "# molde report: {}\n", report.crate_name)?;
    writeln!(out, "{}\n", headline(report))?;
    setup(report, out)?;
    functions(report, out)?;
    gaps(report, out)?;
    unmeasured(report, out)?;
    reading(report, out)
}

/// The result in one sentence, worded as SPEC.md §6 asks.
pub(crate) fn headline(report: &Report) -> String {
    let setup = &report.setup;
    let measured = format!(
        "Under a budget of {} cases per function, with {} at blindness level {:?}",
        setup.cases_per_fn,
        plural(setup.attempted, "rebuild"),
        setup.blindness
    );
    let index = &report.index;
    // A run extracted by an older molde has no sizes, so no weights.
    let Some(share) = index.weighted.or(index.unweighted) else {
        return format!("{measured}, no function has a tightness to report.");
    };
    let over = match (index.counted, index.weighted.zip(index.unweighted)) {
        (1, _) => "1 function".to_owned(),
        (n, Some((_, plain))) => format!(
            "mean over {n} functions, weighted by size; {} unweighted",
            percent(plain)
        ),
        (n, None) => format!("mean over {n} functions, unweighted"),
    };
    format!(
        "{measured}, {} of independent implementations were behaviorally indistinguishable from \
         the original ({over}).",
        percent(share)
    )
}

fn setup(report: &Report, out: &mut String) -> std::fmt::Result {
    let setup = &report.setup;
    let mut row = |name: &str, value: String| writeln!(out, "| {name} | {value} |");
    row("Run", report.run_id.clone())?;
    writeln!(out, "|---|---|")?;
    let mut out = |name: &str, value: String| writeln!(out, "| {name} | {value} |");
    if let Some(commit) = &report.git_commit {
        out("Commit", code_cell(commit))?;
    }
    let agents: Vec<String> = setup.agents.iter().map(ToString::to_string).collect();
    out("Agents", agents.join(", "))?;
    let mut rebuilds = format!(
        "{} attempted, {} successful",
        setup.attempted, setup.successful
    );
    if let Some(rate) = report.rebuild_rate {
        rebuilds.push_str(&format!(" (rebuild rate {})", percent(rate)));
    }
    out("Rebuilds", rebuilds)?;
    let names = if setup.obfuscated {
        "obfuscated"
    } else {
        "original"
    };
    out(
        "Blindness",
        format!("{:?}, with {names} names", setup.blindness),
    )?;
    out(
        "Budget",
        format!(
            "{} cases per function and rebuild, {} ms per call, seed {}",
            setup.cases_per_fn, setup.timeout_ms, setup.seed
        ),
    )?;
    let mut tests = format!(
        "{} visible, {} hidden",
        setup.tests.visible, setup.tests.hidden
    );
    if setup.tests.left_out > 0 {
        tests.push_str(&format!(
            ", {} not converted",
            plural(setup.tests.left_out, "doctest")
        ));
    }
    out("Tests", tests)?;
    out("Calibration", calibration(report).to_owned())?;
    if let Some(proposals) = &report.proposals {
        out("Proposed tests", proposed(proposals))?;
    }
    let cost = &report.cost;
    out(
        "Cost of the rebuilds",
        match (cost.unknown, setup.attempted) {
            (0, _) => format!("${:.2}", cost.known_usd),
            (unknown, all) if unknown == all => "not reported".to_owned(),
            (unknown, _) => format!("${:.2}, and {unknown} not reported", cost.known_usd),
        },
    )
}

/// `3 accepted, for 5 gaps`.
pub(crate) fn proposed(proposals: &[Proposal]) -> String {
    let accepted = proposals
        .iter()
        .filter(|p| matches!(p.verdict, Check::Accepted { .. }))
        .count();
    format!(
        "{accepted} accepted, for {}",
        plural(proposals.len(), "gap")
    )
}

/// Whether the harness was checked, in a few words.
pub(crate) fn calibration(report: &Report) -> &'static str {
    match report.calibration {
        None => "not run: nothing shows that the harness would notice a difference",
        Some(c) if !c.same_budget => "run with another budget: run `molde calibrate` again",
        Some(c) if c.passed => "passed",
        Some(_) => "failed for some functions, which are left out",
    }
}

fn functions(report: &Report, out: &mut String) -> std::fmt::Result {
    let ranked = report.ranked();
    if ranked.is_empty() {
        return Ok(());
    }
    writeln!(out, "\n## Functions\n")?;
    writeln!(
        out,
        "The ones whose rebuilds differ on more inputs come first.\n"
    )?;
    writeln!(
        out,
        "| Function | Tightness (95% interval) | Indistinguishable | Divergence rate | Overfit \
         | Surprises | Ambiguities | Isolated |"
    )?;
    writeln!(out, "|---|---|---|---|---|---|---|---|")?;
    for (function, metrics) in &ranked {
        writeln!(
            out,
            "| {} | {} | {} of {} | {} | {} | {} | {} | {} |",
            code_cell(&function.path),
            tightness(metrics),
            metrics.agreeing,
            metrics.rebuilds.len(),
            metrics.divergence_rate.map_or("–".to_owned(), percent),
            metrics.overfit.len(),
            metrics.surprises,
            metrics.ambiguities,
            metrics.isolated,
        )?;
    }
    let mut first = true;
    for (function, metrics) in &ranked {
        for note in notes(function, metrics) {
            if first {
                writeln!(out)?;
                first = false;
            }
            writeln!(out, "- {}: {note}", code(&function.path))?;
        }
    }
    Ok(())
}

/// `0.40 [0.12, 0.77]`.
pub(crate) fn tightness(metrics: &Metrics) -> String {
    match (metrics.tightness, metrics.interval) {
        (Some(t), Some(i)) => format!("{t:.2} [{:.2}, {:.2}]", i.low, i.high),
        _ => "–".to_owned(),
    }
}

/// What a reader of a function's numbers must know.
fn notes(function: &FunctionReport, metrics: &Metrics) -> Vec<String> {
    let mut notes = Vec::new();
    for overfit in &metrics.overfit {
        let mut why = Vec::new();
        if !overfit.hardcoded.is_empty() {
            let literals: Vec<String> = overfit
                .hardcoded
                .iter()
                .map(|l| code(&cut(l, MAX_SHOWN)))
                .collect();
            why.push(format!(
                "compares its input with literals of the visible tests ({})",
                literals.join(", ")
            ));
        }
        if !overfit.failed_hidden.is_empty() {
            let tests: Vec<String> = overfit.failed_hidden.iter().map(|t| code(t)).collect();
            why.push(format!("fails hidden tests ({})", tests.join(", ")));
        }
        notes.push(format!(
            "{} does not count, it overfits: it {}.",
            overfit.rebuild,
            why.join(" and ")
        ));
    }
    if !metrics.inconclusive.is_empty() {
        notes.push(format!(
            "{} not counted: the comparison did not run to the end, and found nothing until then.",
            metrics.inconclusive.join(", ")
        ));
    }
    if !function.leaked_helpers.is_empty() {
        let helpers: Vec<String> = function.leaked_helpers.iter().map(|h| code(h)).collect();
        notes.push(format!(
            "the agents could read code that the original uses ({}), so its tightness may be too \
             high.",
            helpers.join(", ")
        ));
    }
    if function.calibration == Some(Verdict::Unmeasured) {
        notes.push(
            "no mutant could be made of it, so how much the harness would notice is unknown."
                .to_owned(),
        );
    }
    if !function.normalize.is_default() {
        notes.push(format!(
            "results compared with {}.",
            normalizers(&function.normalize)
        ));
    }
    let n = metrics.rebuilds.len();
    if !function.gaps.is_empty() && n < metrics.consensus_k as usize {
        notes.push(format!(
            "{} cannot tell a surprise: that takes {} that agree.",
            plural(n, "rebuild"),
            metrics.consensus_k
        ));
    }
    notes
}

fn normalizers(normalize: &Normalize) -> String {
    let mut on = Vec::new();
    if let Some(ulps) = normalize.float_ulps {
        on.push(format!("`float_ulps = {ulps}`"));
    }
    if let Some(epsilon) = normalize.float_epsilon {
        on.push(format!("`float_epsilon = {epsilon}`"));
    }
    for (set, name) in [
        (normalize.unordered, "`unordered`"),
        (normalize.err_variant_only, "`err_variant_only`"),
        (normalize.compare_panic_messages, "`compare_panic_messages`"),
    ] {
        if set {
            on.push(name.to_owned());
        }
    }
    on.join(", ")
}

fn gaps(report: &Report, out: &mut String) -> std::fmt::Result {
    let ranked = report.ranked_gaps();
    writeln!(out, "\n## Gaps\n")?;
    if ranked.is_empty() {
        return writeln!(out, "None found under this budget.");
    }
    writeln!(
        out,
        "Inputs on which implementations that pass the tests do not do what the original does.\n\n\
         - **Surprise**: the rebuilds agree with each other and not with the original. Either a \
         hidden requirement, which needs a test, or a bug.\n\
         - **Ambiguity**: several rebuilds differ from the original without a consensus. The tests \
         leave the case open.\n\
         - **Isolated**: a single rebuild differs. Low severity."
    )?;
    for (function, gap) in ranked.iter().take(MAX_GAPS) {
        one_gap(function, gap, out)?;
        if let Some(proposal) = report.proposal(gap) {
            one_proposal(proposal, out)?;
        }
    }
    if ranked.len() > MAX_GAPS {
        writeln!(
            out,
            "\n{} more in `report.json`.",
            plural(ranked.len() - MAX_GAPS, "gap")
        )?;
    }
    Ok(())
}

fn one_gap(function: &FunctionReport, gap: &Gap, out: &mut String) -> std::fmt::Result {
    writeln!(
        out,
        "\n### {}: {} in {}\n",
        gap.id,
        gap.kind,
        code(&function.path)
    )?;
    let mut about = format!("On {}", code(&cut(&gap.input, MAX_SHOWN)));
    if !gap.shape.is_empty() {
        let shape: Vec<String> = gap.shape.iter().map(Feature::to_string).collect();
        about.push_str(&format!(" ({})", shape.join(", ")));
    }
    if gap.inputs.len() > 1 {
        about.push_str(&format!(
            ", and {} like it",
            plural(gap.inputs.len() - 1, "input")
        ));
    }
    writeln!(out, "{about}:\n")?;
    writeln!(out, "| | Does |\n|---|---|")?;
    let did = |text: String| code_cell(&cut(&text, MAX_SHOWN));
    writeln!(out, "| **original** | {} |", did(gap.original.to_string()))?;
    for behavior in &gap.behaviors {
        let does = if behavior.as_original {
            "the same".to_owned()
        } else {
            did(behavior.did.to_string())
        };
        writeln!(out, "| {} | {does} |", behavior.rebuilds.join(", "))?;
    }
    Ok(())
}

fn one_proposal(proposal: &Proposal, out: &mut String) -> std::fmt::Result {
    match (&proposal.verdict, &proposal.test) {
        (Check::Accepted { kills }, Some(test)) => {
            // Longer than any run of backticks in the code.
            let longest = test.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(2) + 1);
            writeln!(
                out,
                "\nThis test passes on the original and fails on {}:\n\n{fence}rust\n{}\n{fence}",
                kills.join(", "),
                test.trim_end()
            )
        }
        (Check::Accepted { .. }, None) => Ok(()),
        (Check::Rejected { reason }, _) => writeln!(out, "\nNo test proposed: {reason}."),
    }
}

/// The functions without a tightness, and why.
fn unmeasured(report: &Report, out: &mut String) -> std::fmt::Result {
    let mut lines = Vec::new();
    for function in &report.functions {
        let why = match &function.status {
            Status::Counted => continue,
            Status::Skipped { reason } => format!("skipped: {reason}"),
            Status::LeftOut { why } => left_out(*why, function),
        };
        lines.push(format!("- {}: {why}", code(&function.path)));
    }
    if lines.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "\n## Not measured\n\n{} of {} selected functions do not count in the index.\n\n{}",
        lines.len(),
        report.index.selected,
        lines.join("\n")
    )
}

pub(crate) fn left_out(why: LeftOut, function: &FunctionReport) -> String {
    match (why, &function.calibration) {
        (LeftOut::BodyKept, _) => {
            "the blank crate had to keep its body, so the agents could read the original".to_owned()
        }
        (LeftOut::Nondeterministic, _) => {
            "nondeterministic: the original does not always do the same as a copy of itself"
                .to_owned()
        }
        (LeftOut::WeakGenerator, Some(Verdict::Weak { kill_rate })) => format!(
            "the generator is too weak for it: it noticed {} of the mutants of the original",
            percent(*kill_rate)
        ),
        (LeftOut::WeakGenerator, _) => "the generator is too weak for it".to_owned(),
        (LeftOut::NoRebuilds, _) => {
            "no rebuild counts: they overfit it, or were not compared to the end".to_owned()
        }
    }
}

fn reading(report: &Report, out: &mut String) -> std::fmt::Result {
    let tests = &report.setup.tests;
    writeln!(
        out,
        "\n## How to read this\n\n\
         - Tightness is the share of rebuilds with no divergence found. It measures how much the \
         tests constrain what these agents would plausibly write, not how complete the tests are. \
         Rebuilds by the same model tend to resemble each other, which hides gaps.\n\
         - Finding no divergence is not a proof of equivalence: another budget may find one.\n\
         - The divergence rate is the share of the inputs molde generates, which are not the \
         inputs callers pass."
    )?;
    if tests.hidden == 0 {
        writeln!(
            out,
            "- The agents saw the whole suite, so no hidden test could show that a rebuild \
             overfits: only comparisons with the tests' literals could."
        )
    } else {
        writeln!(
            out,
            "- The agents saw {} of {} tests. A rebuild that fails a hidden test of a function \
             counts as overfit to it and leaves its tightness, which is then about \
             implementations that pass the hidden tests too. Overfit does not imply bad faith: \
             the visible tests may just leave open what the hidden one fixes.",
            tests.visible,
            tests.visible + tests.hidden
        )
    }
}

/// `text` as a code span, whatever it holds.
fn code(text: &str) -> String {
    let text = text.replace(['\n', '\r'], " ");
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    if longest == 0 {
        return format!("`{text}`");
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence} {text} {fence}")
}

/// The same inside a table, where a `|` would end the cell even in code.
fn code_cell(text: &str) -> String {
    code(text).replace('|', "\\|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_spans_hold_anything() {
        assert_eq!(code("f(1)"), "`f(1)`");
        assert_eq!(code("a`b"), "`` a`b ``");
        assert_eq!(code("a``b\nc"), "``` a``b c ```");
        assert_eq!(code_cell("a|b"), "`a\\|b`");
    }
}
