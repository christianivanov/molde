mod error;

pub use error::ParseError;

pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut chars = input.chars().peekable();
    let mut total: u64 = 0;
    while chars.peek().is_some() {
        let mut value: Option<u64> = None;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            chars.next();
            let v = value.unwrap_or(0);
            value = Some(
                v.checked_mul(10)
                    .and_then(|v| v.checked_add(d.into()))
                    .ok_or(ParseError::Overflow)?,
            );
        }
        let unit = chars.next();
        let (value, unit) = match (value, unit) {
            (Some(v), Some(u)) => (v, u),
            (None, Some(_)) => return Err(ParseError::MissingNumber),
            (Some(_), None) => return Err(ParseError::MissingUnit),
            (None, None) => unreachable!(),
        };
        let scale: u64 = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            u => return Err(ParseError::UnknownUnit(u)),
        };
        let part = value.checked_mul(scale).ok_or(ParseError::Overflow)?;
        total = total.checked_add(part).ok_or(ParseError::Overflow)?;
    }
    Ok(total)
}
