//! Summary statistics.

// Planted gap (SPEC §11): every test input has an odd length, so the tests do not say what the
// median of an even-length slice is.

/// The median of `values`, or `None` if it is empty.
///
/// For an even number of values it is the mean of the two middle ones. Values are ordered with
/// [`f64::total_cmp`].
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let sorted = sorted_copy(values);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

fn sorted_copy(values: &[f64]) -> Vec<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted
}

#[cfg(test)]
mod tests {
    use super::median;

    #[test]
    fn empty_has_no_median() {
        assert_eq!(median(&[]), None);
    }

    #[test]
    fn single_value() {
        assert_eq!(median(&[4.5]), Some(4.5));
    }

    #[test]
    fn three_unsorted_values() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
    }

    #[test]
    fn five_values_with_negatives() {
        assert_eq!(median(&[-7.0, 10.0, 0.5, -1.0, 3.0]), Some(0.5));
    }

    #[test]
    fn repeated_values() {
        assert_eq!(median(&[2.0, 2.0, 9.0]), Some(2.0));
    }

    #[test]
    fn does_not_reorder_the_input() {
        let values = [5.0, 1.0, 3.0];
        let _ = median(&values);
        assert_eq!(values, [5.0, 1.0, 3.0]);
    }
}
