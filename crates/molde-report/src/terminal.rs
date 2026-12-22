//! The summary `molde report` prints (SPEC.md §5.7).

use crate::markdown::{calibration, headline, left_out, proposed, tightness};
use crate::model::{Report, Status};
use crate::percent;

/// How many functions the summary lists.
const WORST: usize = 10;

/// The index of the crate and its worst functions, for a terminal.
pub fn terminal(report: &Report) -> String {
    let mut lines = vec![headline(report)];
    if report
        .calibration
        .is_none_or(|c| !c.passed || !c.same_budget)
    {
        lines.push(format!("calibration: {}", calibration(report)));
    }
    let ranked = report.ranked();
    if !ranked.is_empty() {
        lines.push(String::new());
        lines.push(if ranked.len() > WORST {
            format!("the {WORST} worst of {} functions:", ranked.len())
        } else {
            "functions, the worst first:".to_owned()
        });
    }
    let shown = &ranked[..ranked.len().min(WORST)];
    let width = shown.iter().map(|(f, _)| f.path.len()).max().unwrap_or(0);
    for (function, metrics) in shown {
        let mut line = format!(
            "  {:width$}  tightness {} ({} of {} rebuilds)",
            function.path,
            tightness(metrics),
            metrics.agreeing,
            metrics.rebuilds.len(),
        );
        if let Some(rate) = metrics.divergence_rate {
            line.push_str(&format!(", differ on {} of inputs", percent(rate)));
        }
        for (n, what) in [
            (metrics.surprises, "surprise"),
            (metrics.ambiguities, "ambiguity"),
            (metrics.isolated, "isolated"),
            (metrics.overfit.len(), "overfit"),
        ] {
            if n > 0 {
                line.push_str(&format!(", {what}: {n}"));
            }
        }
        lines.push(line);
    }
    if let Some(proposals) = &report.proposals {
        lines.push(String::new());
        lines.push(format!("proposed tests: {}", proposed(proposals)));
    }
    let left: Vec<String> = report
        .functions
        .iter()
        .filter_map(|f| match &f.status {
            Status::Counted => None,
            Status::Skipped { reason } => Some(format!("  {}: skipped: {reason}", f.path)),
            Status::LeftOut { why } => Some(format!("  {}: {}", f.path, left_out(*why, f))),
        })
        .collect();
    if !left.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "not measured, {} of {}:",
            left.len(),
            report.index.selected
        ));
        lines.extend(left);
    }
    lines.join("\n") + "\n"
}
