mod error;

pub use error::ParseError;

pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut total: u64 = 0;
    let mut digits = String::new();
    for c in input.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if digits.is_empty() {
            return Err(ParseError::MissingNumber);
        }
        let count: u64 = digits.parse().map_err(|_| ParseError::Overflow)?;
        digits.clear();
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            other => return Err(ParseError::UnknownUnit(other)),
        };
        total = count
            .checked_mul(unit)
            .and_then(|secs| total.checked_add(secs))
            .ok_or(ParseError::Overflow)?;
    }
    if !digits.is_empty() {
        digits.parse::<u64>().map_err(|_| ParseError::Overflow)?;
        return Err(ParseError::MissingUnit);
    }
    Ok(total)
}
