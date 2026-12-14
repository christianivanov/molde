//! Matching function paths against the `include` / `exclude` globs of `[target]`.
//!
//! A glob is a module path such as `crate::parse::*`. Within a segment, `*` matches any run of
//! characters. A segment that is exactly `**` matches any number of whole segments, none
//! included: `crate::**::parse` matches `crate::parse` and `crate::a::b::parse`.

use molde_core::config::TargetConfig;

use crate::ExtractError;

/// One compiled glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathGlob {
    text: String,
    segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// `**`
    AnySegments,
    /// A segment, possibly with `*` wildcards.
    Pattern(String),
}

impl PathGlob {
    pub fn parse(text: &str) -> Result<Self, ExtractError> {
        let invalid = |reason: &str| ExtractError::InvalidGlob {
            glob: text.to_owned(),
            reason: reason.to_owned(),
        };
        let mut parts = text.split("::");
        if parts.next() != Some("crate") {
            return Err(invalid("it must start with `crate::`"));
        }
        let segments: Vec<Segment> = parts
            .map(|part| match part {
                "" => Err(invalid("it has an empty segment")),
                "**" => Ok(Segment::AnySegments),
                _ if part.contains("**") => Err(invalid("`**` must be a whole segment")),
                _ => Ok(Segment::Pattern(part.to_owned())),
            })
            .collect::<Result<_, _>>()?;
        if segments.is_empty() {
            return Err(invalid("it must name something after `crate::`"));
        }
        Ok(Self {
            text: text.to_owned(),
            segments,
        })
    }

    /// The glob as written.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether `path` (such as `crate::stats::median`) matches.
    pub fn matches(&self, path: &str) -> bool {
        let mut parts = path.split("::");
        if parts.next() != Some("crate") {
            return false;
        }
        let parts: Vec<&str> = parts.collect();
        matches_from(&self.segments, &parts)
    }
}

fn matches_from(globs: &[Segment], parts: &[&str]) -> bool {
    match globs.split_first() {
        None => parts.is_empty(),
        Some((Segment::AnySegments, rest)) => {
            (0..=parts.len()).any(|skip| matches_from(rest, &parts[skip..]))
        }
        Some((Segment::Pattern(pattern), rest)) => parts
            .split_first()
            .is_some_and(|(part, tail)| segment_matches(pattern, part) && matches_from(rest, tail)),
    }
}

/// `*` matches any run of characters within one segment.
fn segment_matches(pattern: &str, text: &str) -> bool {
    let mut pieces = pattern.split('*');
    let Some(first) = pieces.next() else {
        return text.is_empty();
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else {
        // No `*` at all: an exact match.
        return rest.is_empty();
    };
    for piece in middle {
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The `include` / `exclude` pair of `[target]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnFilter {
    include: Vec<PathGlob>,
    exclude: Vec<PathGlob>,
}

impl FnFilter {
    pub fn new<S: AsRef<str>>(include: &[S], exclude: &[S]) -> Result<Self, ExtractError> {
        let compile = |globs: &[S]| {
            globs
                .iter()
                .map(|g| PathGlob::parse(g.as_ref()))
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Self {
            include: compile(include)?,
            exclude: compile(exclude)?,
        })
    }

    pub fn from_config(target: &TargetConfig) -> Result<Self, ExtractError> {
        Self::new(&target.include, &target.exclude)
    }

    /// Selects everything: `include = ["crate::**"]`, no `exclude`.
    pub fn all() -> Self {
        Self {
            include: vec![PathGlob {
                text: "crate::**".to_owned(),
                segments: vec![Segment::AnySegments],
            }],
            exclude: Vec::new(),
        }
    }

    /// Whether a function with this declared path is selected: some `include` glob matches it
    /// and no `exclude` glob does.
    pub fn matches(&self, path: &str) -> bool {
        self.include.iter().any(|g| g.matches(path))
            && !self.exclude.iter().any(|g| g.matches(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glob(text: &str) -> PathGlob {
        PathGlob::parse(text).unwrap()
    }

    #[test]
    fn exact_paths() {
        assert!(glob("crate::stats::median").matches("crate::stats::median"));
        assert!(!glob("crate::stats::median").matches("crate::stats::mean"));
        assert!(!glob("crate::stats").matches("crate::stats::median"));
    }

    #[test]
    fn star_stays_within_a_segment() {
        let g = glob("crate::parse::*");
        assert!(g.matches("crate::parse::number"));
        assert!(!g.matches("crate::parse::inner::number"));
        assert!(!g.matches("crate::parse"));
        assert!(glob("crate::*::new").matches("crate::Point::new"));
    }

    #[test]
    fn star_inside_a_segment() {
        assert!(glob("crate::parse_*").matches("crate::parse_duration"));
        assert!(glob("crate::parse_*").matches("crate::parse_"));
        assert!(!glob("crate::parse_*").matches("crate::parser"));
        assert!(glob("crate::*_v2").matches("crate::encode_v2"));
        assert!(glob("crate::a*b*c").matches("crate::aXXbYYc"));
        assert!(!glob("crate::a*b*c").matches("crate::aXXcYYb"));
        assert!(!glob("crate::ab*ba").matches("crate::aba"));
    }

    #[test]
    fn double_star_spans_any_number_of_segments() {
        let g = glob("crate::**");
        assert!(g.matches("crate::f"));
        assert!(g.matches("crate::a::b::c::f"));
        let g = glob("crate::**::parse");
        assert!(g.matches("crate::parse"));
        assert!(g.matches("crate::a::b::parse"));
        assert!(!g.matches("crate::a::parse::x"));
        let g = glob("crate::internal::**");
        assert!(g.matches("crate::internal::f"));
        assert!(!g.matches("crate::internals::f"));
    }

    #[test]
    fn rejects_malformed_globs() {
        for bad in [
            "stats::*",
            "crate",
            "crate::",
            "crate::a::::b",
            "crate::a**",
        ] {
            assert!(PathGlob::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn exclude_wins_over_include() {
        let filter = FnFilter::new(&["crate::**"], &["crate::internal::**"]).unwrap();
        assert!(filter.matches("crate::api::f"));
        assert!(!filter.matches("crate::internal::f"));
        assert!(FnFilter::all().matches("crate::a::b"));
        let none = FnFilter::new::<&str>(&[], &[]).unwrap();
        assert!(!none.matches("crate::f"));
    }

    #[test]
    fn the_default_config_selects_everything() {
        let filter = FnFilter::from_config(&TargetConfig::default()).unwrap();
        assert_eq!(filter, FnFilter::all());
    }
}
