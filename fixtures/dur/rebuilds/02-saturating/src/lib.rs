mod error;

pub use error::ParseError;

pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut total: u64 = 0;
    let mut current: Option<u64> = None;
    for c in input.chars() {
        if let Some(d) = c.to_digit(10) {
            let n = current.unwrap_or(0);
            current = Some(n.saturating_mul(10).saturating_add(u64::from(d)));
        } else {
            let n = current.take().ok_or(ParseError::MissingNumber)?;
            let secs = seconds_per(c).ok_or(ParseError::UnknownUnit(c))?;
            total = total.saturating_add(n.saturating_mul(secs));
        }
    }
    match current {
        Some(_) => Err(ParseError::MissingUnit),
        None => Ok(total),
    }
}

fn seconds_per(unit: char) -> Option<u64> {
    Some(match unit {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        _ => return None,
    })
}
