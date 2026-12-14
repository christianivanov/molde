//! Parses compact durations such as `1h30m` into seconds.

// Planted gap (SPEC §11): no test reaches `u64` overflow, so the tests do not say whether a huge
// duration saturates, is an error or panics.

mod error;

pub use error::ParseError;

/// Parses a sequence of `<number><unit>` pairs and returns the total number of seconds.
///
/// Units are `s`, `m`, `h` and `d`. Units may repeat (`1m1m` is 120). Overflow is an error.
///
/// ```
/// use dur::{parse_duration, ParseError};
///
/// # fn main() -> Result<(), ParseError> {
/// assert_eq!(parse_duration("1h1s")?, 3_601);
/// # Ok(())
/// # }
/// ```
///
/// ```should_panic
/// dur::parse_duration("ten seconds").unwrap();
/// ```
///
/// ```text
/// 90s, 5m, 1h30m, 2d
/// ```
pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut total: u64 = 0;
    let mut number: Option<u64> = None;
    for c in input.chars() {
        if let Some(digit) = c.to_digit(10) {
            let next = number
                .unwrap_or(0)
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(digit)))
                .ok_or(ParseError::Overflow)?;
            number = Some(next);
        } else {
            let count = number.take().ok_or(ParseError::MissingNumber)?;
            let unit = unit_seconds(c).ok_or(ParseError::UnknownUnit(c))?;
            total = count
                .checked_mul(unit)
                .and_then(|secs| total.checked_add(secs))
                .ok_or(ParseError::Overflow)?;
        }
    }
    if number.is_some() {
        return Err(ParseError::MissingUnit);
    }
    Ok(total)
}

fn unit_seconds(unit: char) -> Option<u64> {
    match unit {
        's' => Some(1),
        'm' => Some(60),
        'h' => Some(3_600),
        'd' => Some(86_400),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds() {
        assert_eq!(parse_duration("90s"), Ok(90));
    }

    #[test]
    fn minutes() {
        assert_eq!(parse_duration("5m"), Ok(300));
    }

    #[test]
    fn hours_and_minutes() {
        assert_eq!(parse_duration("1h30m"), Ok(5_400));
    }

    #[test]
    fn days() {
        assert_eq!(parse_duration("2d"), Ok(172_800));
    }

    #[test]
    fn zero() {
        assert_eq!(parse_duration("0s"), Ok(0));
    }

    #[test]
    fn units_may_repeat() {
        assert_eq!(parse_duration("1m1m"), Ok(120));
    }

    #[test]
    fn empty_input() {
        assert_eq!(parse_duration(""), Err(ParseError::Empty));
    }

    #[test]
    fn unit_without_a_number() {
        assert_eq!(parse_duration("h"), Err(ParseError::MissingNumber));
    }

    #[test]
    fn unknown_unit() {
        assert_eq!(parse_duration("10x"), Err(ParseError::UnknownUnit('x')));
    }

    #[test]
    fn number_without_a_unit() {
        assert_eq!(parse_duration("15"), Err(ParseError::MissingUnit));
    }
}
