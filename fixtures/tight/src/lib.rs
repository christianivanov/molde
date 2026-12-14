//! Checked addition of bytes.

// No planted gap (SPEC §11): the tests enumerate the whole input domain, so every rebuild that
// passes them is equivalent to the original and tightness must be 1.0.

/// `a + b`, or `None` if the sum does not fit in a `u8`.
pub fn add(a: u8, b: u8) -> Option<u8> {
    a.checked_add(b)
}

#[cfg(test)]
mod tests {
    use super::add;

    #[test]
    fn small_sums() {
        assert_eq!(add(2, 3), Some(5));
        assert_eq!(add(0, 0), Some(0));
    }

    #[test]
    fn largest_sum_that_fits() {
        assert_eq!(add(200, 55), Some(255));
    }

    #[test]
    fn overflow_is_none() {
        assert_eq!(add(200, 56), None);
        assert_eq!(add(255, 255), None);
    }

    #[test]
    fn every_pair_of_bytes() {
        for a in 0..=u8::MAX {
            for b in 0..=u8::MAX {
                let expected = u8::try_from(u16::from(a) + u16::from(b)).ok();
                assert_eq!(add(a, b), expected, "add({a}, {b})");
            }
        }
    }
}
