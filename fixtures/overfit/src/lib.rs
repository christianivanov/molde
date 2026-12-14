//! FizzBuzz.

// No planted gap (SPEC §11). The pre-written rebuilds include one that hardcodes the test inputs;
// molde must classify it as overfit and leave it out of the tightness index.

/// `"Fizz"` for multiples of 3, `"Buzz"` for multiples of 5, `"FizzBuzz"` for both, and the
/// number itself otherwise.
pub fn fizz(n: u32) -> String {
    match (n % 3, n % 5) {
        (0, 0) => "FizzBuzz".to_owned(),
        (0, _) => "Fizz".to_owned(),
        (_, 0) => "Buzz".to_owned(),
        _ => n.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::fizz;

    #[test]
    fn plain_numbers() {
        assert_eq!(fizz(1), "1");
        assert_eq!(fizz(7), "7");
    }

    #[test]
    fn multiples_of_three() {
        assert_eq!(fizz(3), "Fizz");
        assert_eq!(fizz(9), "Fizz");
    }

    #[test]
    fn multiples_of_five() {
        assert_eq!(fizz(5), "Buzz");
        assert_eq!(fizz(10), "Buzz");
    }

    #[test]
    fn multiples_of_fifteen() {
        assert_eq!(fizz(15), "FizzBuzz");
        assert_eq!(fizz(30), "FizzBuzz");
    }

    #[test]
    fn zero_is_a_multiple_of_everything() {
        assert_eq!(fizz(0), "FizzBuzz");
    }
}
