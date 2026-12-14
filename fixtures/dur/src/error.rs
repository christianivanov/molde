use std::fmt;

/// Why a duration could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The input is empty.
    Empty,
    /// A unit is not preceded by a number, as in `h` or `1hm`.
    MissingNumber,
    /// The input ends with a number that has no unit, as in `15`.
    MissingUnit,
    /// A character that is neither a digit nor a known unit.
    UnknownUnit(char),
    /// The total does not fit in a `u64`.
    Overflow,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => f.write_str("empty duration"),
            ParseError::MissingNumber => f.write_str("unit without a number"),
            ParseError::MissingUnit => f.write_str("number without a unit"),
            ParseError::UnknownUnit(c) => write!(f, "unknown unit `{c}`"),
            ParseError::Overflow => f.write_str("duration overflows u64 seconds"),
        }
    }
}

impl std::error::Error for ParseError {}
