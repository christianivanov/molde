mod error;

pub use error::ParseError;

pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut total: u128 = 0;
    let mut number: Option<u128> = None;
    for c in input.chars() {
        if c.is_ascii_digit() {
            let n = number.unwrap_or(0) * 10 + u128::from(c as u8 - b'0');
            if n > u128::from(u64::MAX) {
                return Err(ParseError::Overflow);
            }
            number = Some(n);
            continue;
        }
        let Some(n) = number.take() else {
            return Err(ParseError::MissingNumber);
        };
        let unit: u128 = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => return Err(ParseError::UnknownUnit(c)),
        };
        total += n * unit;
        if total > u128::from(u64::MAX) {
            return Err(ParseError::Overflow);
        }
    }
    if number.is_some() {
        return Err(ParseError::MissingUnit);
    }
    Ok(total as u64)
}
