pub fn fizz(n: u32) -> String {
    let three = n.is_multiple_of(3);
    let five = n.is_multiple_of(5);
    match (three, five) {
        (true, true) => "FizzBuzz".into(),
        (true, _) => "Fizz".into(),
        (_, true) => "Buzz".into(),
        _ => format!("{n}"),
    }
}
