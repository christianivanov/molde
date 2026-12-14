use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    MissingNumber,
    MissingUnit,
    UnknownUnit(char),
    Overflow,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "empty duration"),
            ParseError::MissingNumber => write!(f, "unit without a number"),
            ParseError::MissingUnit => write!(f, "number without a unit"),
            ParseError::UnknownUnit(c) => write!(f, "unknown unit `{c}`"),
            ParseError::Overflow => write!(f, "duration overflows u64 seconds"),
        }
    }
}

impl std::error::Error for ParseError {}
