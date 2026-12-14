pub fn slugify(input: &str) -> String {
    let mut slug = String::new();
    let mut pending = false;
    for c in input.chars() {
        if c.is_alphanumeric() {
            if pending && !slug.is_empty() {
                slug.push('-');
            }
            pending = false;
            slug.extend(c.to_lowercase());
        } else {
            pending = true;
        }
    }
    slug
}
