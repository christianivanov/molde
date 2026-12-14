//! Calendar helpers.

// Planted bug (SPEC §11): `is_leap` forgets the 400-year rule, so it says 2000 was not a leap
// year. The tests cover the 4- and 100-year rules but never a multiple of 400, so they pass.
// Correct rebuilds must make molde classify the difference as a surprise.

/// Whether `year` is a leap year in the Gregorian calendar.
pub fn is_leap(year: u32) -> bool {
    year.is_multiple_of(4) && !year.is_multiple_of(100)
}

#[cfg(test)]
mod tests {
    use super::is_leap;

    #[test]
    fn divisible_by_four() {
        assert!(is_leap(2024));
        assert!(is_leap(1996));
        assert!(is_leap(4));
    }

    #[test]
    fn not_divisible_by_four() {
        assert!(!is_leap(2023));
        assert!(!is_leap(2019));
        assert!(!is_leap(1));
    }

    #[test]
    fn centuries_are_not_leap() {
        assert!(!is_leap(1900));
        assert!(!is_leap(2100));
    }
}
