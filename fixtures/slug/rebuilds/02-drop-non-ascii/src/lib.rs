pub fn slugify(input: &str) -> String {
    let mut slug = String::new();
    let mut gap = false;
    for c in input.chars() {
        if !c.is_ascii() {
            continue;
        }
        if c.is_ascii_alphanumeric() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    slug
}
