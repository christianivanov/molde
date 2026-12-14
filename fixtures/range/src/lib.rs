//! Clamping integers into a range.

// Planted gap (SPEC §11): no test has `lo > hi`, so the tests do not say what happens with an
// inverted range.

/// Clamps `value` into `lo..=hi`.
pub fn clamp_range(value: i64, lo: i64, hi: i64) -> i64 {
    value.max(lo).min(hi)
}

#[cfg(test)]
mod tests {
    use super::clamp_range;

    #[test]
    fn inside_the_range() {
        assert_eq!(clamp_range(5, 0, 10), 5);
    }

    #[test]
    fn below_the_range() {
        assert_eq!(clamp_range(-3, 0, 10), 0);
    }

    #[test]
    fn above_the_range() {
        assert_eq!(clamp_range(42, 0, 10), 10);
    }

    #[test]
    fn on_the_bounds() {
        assert_eq!(clamp_range(0, 0, 10), 0);
        assert_eq!(clamp_range(10, 0, 10), 10);
    }

    #[test]
    fn single_point_range() {
        assert_eq!(clamp_range(-100, 7, 7), 7);
        assert_eq!(clamp_range(100, 7, 7), 7);
    }

    #[test]
    fn negative_range() {
        assert_eq!(clamp_range(-50, -20, -10), -20);
    }

    #[test]
    fn extreme_values() {
        assert_eq!(clamp_range(i64::MIN, -1, 1), -1);
        assert_eq!(clamp_range(i64::MAX, -1, 1), 1);
    }
}
