//! The statistics of SPEC.md §6.

use serde::{Deserialize, Serialize};

/// The normal quantile of a two-sided 95% interval.
const Z: f64 = 1.959_963_984_540_054;

/// A 95% confidence interval for a share.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
}

/// The 95% Wilson score interval for `k` successes in `n` trials. `None` without trials.
pub fn wilson(k: usize, n: usize) -> Option<Interval> {
    if n == 0 {
        return None;
    }
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let z2 = Z * Z;
    let center = (p + z2 / (2.0 * n)) / (1.0 + z2 / n);
    let half = Z / (1.0 + z2 / n) * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt();
    Some(Interval {
        // Exact at the ends, where rounding would leave 1e-17.
        low: if k == 0.0 {
            0.0
        } else {
            (center - half).max(0.0)
        },
        high: if k == n {
            1.0
        } else {
            (center + half).min(1.0)
        },
    })
}

/// The mean of `values`, `None` if there are none.
pub(crate) fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// The mean of `(value, weight)` pairs, `None` if they weigh nothing.
pub(crate) fn weighted_mean(values: &[(f64, usize)]) -> Option<f64> {
    let total: usize = values.iter().map(|(_, w)| w).sum();
    (total > 0).then(|| values.iter().map(|(v, w)| v * *w as f64).sum::<f64>() / total as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(interval: Interval, low: f64, high: f64) {
        assert!(
            (interval.low - low).abs() < 5e-4 && (interval.high - high).abs() < 5e-4,
            "{interval:?}"
        );
    }

    #[test]
    fn wilson_intervals() {
        assert_eq!(wilson(0, 0), None);
        // z² / (n + z²) is the closed form at the ends.
        close(wilson(0, 5).unwrap(), 0.0, 0.4345);
        close(wilson(5, 5).unwrap(), 0.5655, 1.0);
        close(wilson(5, 10).unwrap(), 0.2366, 0.7634);
        close(wilson(2, 5).unwrap(), 0.1176, 0.7693);
        assert_eq!(wilson(0, 5).unwrap().low, 0.0);
        assert_eq!(wilson(5, 5).unwrap().high, 1.0);
    }

    #[test]
    fn means() {
        assert_eq!(mean(&[]), None);
        assert_eq!(mean(&[0.0, 1.0]), Some(0.5));
        assert_eq!(weighted_mean(&[(0.0, 30), (1.0, 10)]), Some(0.25));
        assert_eq!(weighted_mean(&[(1.0, 0)]), None);
    }
}
