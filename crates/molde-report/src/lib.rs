//! Renders run results as JSON (canonical), Markdown and a terminal summary (SPEC.md §5.7).
//!
//! [`Report::new`] computes the metrics of SPEC.md §6 from what the other steps left in a run:
//! `run.json`, `extract.json`, `diff.json`, `overfit.json`, `gaps.json` and, if there is one,
//! `calibration.json`. Serialized, it is `report.json`; [`markdown`] and [`terminal`] render it.
//!
//! No number stands alone: each rendering says how many rebuilds, which budget and which
//! blindness level it was measured with.

mod markdown;
mod metrics;
mod model;
mod terminal;

pub use markdown::markdown;
pub use metrics::{Interval, wilson};
pub use model::{
    Calibration, Cost, FunctionReport, Index, Inputs, LeftOut, Metrics, Overfit,
    REPORT_SCHEMA_VERSION, RebuildMetrics, Report, ReportError, Setup, Status, TestCounts,
};
pub use terminal::terminal;

/// `n` of `what`, in the plural when it is due.
fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `text`, cut to at most `max` characters.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars()
        .take(max.saturating_sub(1))
        .chain(['…'])
        .collect()
}

/// A share as a percentage. Never rounds to 0% or 100% what is not.
fn percent(share: f64) -> String {
    let value = share * 100.0;
    if share > 0.0 && value < 0.1 {
        "<0.1%".to_owned()
    } else if share < 1.0 && value > 99.9 {
        ">99.9%".to_owned()
    } else if value < 10.0 && value.fract() != 0.0 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_do_not_hide_what_is_there() {
        assert_eq!(percent(0.0), "0%");
        assert_eq!(percent(0.0005), "<0.1%");
        assert_eq!(percent(0.0125), "1.2%");
        assert_eq!(percent(0.6), "60%");
        assert_eq!(percent(0.9995), ">99.9%");
        assert_eq!(percent(1.0), "100%");
    }

    #[test]
    fn cuts_count_characters() {
        assert_eq!(cut("ñandú", 5), "ñandú");
        assert_eq!(cut("ñandúes", 5), "ñand…");
    }
}
