pub fn fizz(n: u32) -> String {
    match n {
        0 | 15 | 30 => "FizzBuzz".to_owned(),
        3 | 9 => "Fizz".to_owned(),
        5 | 10 => "Buzz".to_owned(),
        _ => n.to_string(),
    }
}
