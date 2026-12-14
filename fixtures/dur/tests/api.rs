//! The public API, as a caller sees it.

use dur::{ParseError, parse_duration};

#[test]
fn a_day_and_a_half() {
    assert_eq!(parse_duration("1d12h"), Ok(129_600));
}

#[test]
fn errors_are_displayable() {
    let err = parse_duration("5y").unwrap_err();
    assert_eq!(err, ParseError::UnknownUnit('y'));
    assert_eq!(err.to_string(), "unknown unit `y`");
}

#[test]
fn whitespace_is_not_allowed() {
    assert_eq!(parse_duration("1h 30m"), Err(ParseError::MissingNumber));
}
