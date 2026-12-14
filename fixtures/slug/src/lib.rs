//! Turns arbitrary titles into URL slugs.

// Planted gap (SPEC §11): every test input is ASCII, so the tests say nothing about `é` or `ß`.

/// Converts `input` into a lowercase, hyphen-separated slug.
///
/// ASCII letters and digits are kept (lowercased). Every other character is a separator: a run of
/// separators becomes one hyphen, and leading or trailing separators are dropped.
///
/// ```
/// assert_eq!(slug::slugify("Hello, World!"), "hello-world");
/// ```
///
/// Slugs are stable: slugifying twice changes nothing.
///
/// ```
/// # use slug::slugify;
/// let once = slugify("Rust 2024: what's new?");
/// assert_eq!(slugify(&once), once);
/// ```
pub fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut pending_hyphen = false;
    for c in input.chars() {
        match fold(c) {
            Some(kept) => {
                if pending_hyphen && !slug.is_empty() {
                    slug.push('-');
                }
                pending_hyphen = false;
                slug.push(kept);
            }
            None => pending_hyphen = true,
        }
    }
    slug
}

/// Lowercases ASCII letters and digits; anything else is a separator.
fn fold(c: char) -> Option<char> {
    c.is_ascii_alphanumeric().then(|| c.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::slugify;

    #[test]
    fn lowercases_and_joins_words() {
        assert_eq!(slugify("Hello World"), "hello-world");
    }

    #[test]
    fn punctuation_is_a_separator() {
        assert_eq!(slugify("Rust, in 2024!"), "rust-in-2024");
    }

    #[test]
    fn runs_of_separators_collapse() {
        assert_eq!(slugify("a  --  b"), "a-b");
    }

    #[test]
    fn trims_leading_and_trailing_separators() {
        assert_eq!(slugify("  --hello--  "), "hello");
    }

    #[test]
    fn keeps_digits() {
        assert_eq!(slugify("Top 10 Tips"), "top-10-tips");
    }

    #[test]
    fn an_existing_slug_is_unchanged() {
        assert_eq!(slugify("already-a-slug"), "already-a-slug");
    }

    #[test]
    fn empty_input() {
        assert_eq!(slugify(""), "");
    }

    #[test]
    fn only_separators() {
        assert_eq!(slugify("!!! ???"), "");
    }
}
