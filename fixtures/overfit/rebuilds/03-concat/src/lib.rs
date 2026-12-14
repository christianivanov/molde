pub fn fizz(n: u32) -> String {
    let mut out = String::new();
    if n % 3 == 0 {
        out.push_str("Fizz");
    }
    if n % 5 == 0 {
        out.push_str("Buzz");
    }
    if out.is_empty() {
        out = n.to_string();
    }
    out
}
