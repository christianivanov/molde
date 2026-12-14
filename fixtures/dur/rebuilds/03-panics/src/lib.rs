mod error;

pub use error::ParseError;

pub fn parse_duration(input: &str) -> Result<u64, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut total = 0u64;
    let mut number = None;
    for c in input.chars() {
        match c {
            '0'..='9' => {
                let digit = u64::from(c as u8 - b'0');
                let so_far: u64 = number.unwrap_or(0);
                let next = so_far
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(digit))
                    .expect("number too large");
                number = Some(next);
            }
            _ => {
                let n = number.take().ok_or(ParseError::MissingNumber)?;
                let factor = match c {
                    's' => 1,
                    'm' => 60,
                    'h' => 3600,
                    'd' => 86400,
                    _ => return Err(ParseError::UnknownUnit(c)),
                };
                let secs = n.checked_mul(factor).expect("duration overflow");
                total = total.checked_add(secs).expect("duration overflow");
            }
        }
    }
    if number.is_some() {
        Err(ParseError::MissingUnit)
    } else {
        Ok(total)
    }
}
