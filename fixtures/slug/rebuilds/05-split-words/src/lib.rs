pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    let words = input.split(|c: char| {
        !(c.is_ascii_lowercase() || c.is_ascii_uppercase() || c.is_ascii_digit())
    });
    for word in words {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&word.to_lowercase());
    }
    out
}
