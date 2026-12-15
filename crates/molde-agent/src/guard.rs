//! Puts back what an agent must not change, before molde verifies its rebuild.
//!
//! The instructions forbid changing tests, `Cargo.toml` or anything but the implementation. An
//! agent that does anyway could pass the visible tests by weakening them. So, whatever the
//! agent did, molde restores the workspace as it found it everywhere outside `src/`, and the
//! test items (`#[cfg(test)]`, `#[test]`) of every source file it found. It reports what it had
//! to restore, which says something about the agent.

use std::fs;
use std::path::{Path, PathBuf};

use molde_sandbox::Sandbox;
use syn::Item;

use crate::mock::{is_test_item, splice_tests, walk};
use crate::{AgentError, io};

/// What [`restore`] had to undo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restored {
    /// Files put back as found: changed or deleted outside `src/`, or whose tests changed.
    pub files: Vec<String>,
    /// Files the agent added outside `src/`, removed.
    pub removed: Vec<String>,
}

impl Restored {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.removed.is_empty()
    }

    /// One line for a rebuild's summary, empty if nothing was restored.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.files.is_empty() {
            parts.push(format!("restored {}", self.files.join(", ")));
        }
        if !self.removed.is_empty() {
            parts.push(format!("removed {}", self.removed.join(", ")));
        }
        parts.join("; ")
    }
}

/// Restores in `sandbox` what the agent must not change, comparing with `found`, an export of
/// the workspace taken before the agent ran.
pub fn restore(sandbox: &mut Sandbox, found: &Path) -> Result<Restored, AgentError> {
    let after = tempfile::tempdir().map_err(|e| io(Path::new("tempdir"), e))?;
    sandbox.export(after.path())?;
    let before = files(found)?;
    let now = files(after.path())?;
    let mut restored = Restored::default();

    for rel in &before {
        let name = slash(rel);
        let original = fs::read(found.join(rel)).map_err(|e| io(&found.join(rel), e))?;
        let current = fs::read(after.path().join(rel)).ok();
        if in_src(rel) {
            let Some(current) = current else {
                // A deleted source file: put back, or the crate does not build.
                sandbox.write_file(&name, &original)?;
                restored.files.push(name);
                continue;
            };
            if rel.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let (Ok(original), Ok(current)) =
                (String::from_utf8(original), String::from_utf8(current))
            else {
                continue;
            };
            if let Some(fixed) = with_original_tests(&current, &original) {
                sandbox.write_file(&name, fixed.as_bytes())?;
                restored.files.push(name);
            }
        } else if current.as_deref() != Some(&original[..]) {
            sandbox.write_file(&name, &original)?;
            restored.files.push(name);
        }
    }
    for rel in now.iter().filter(|r| !in_src(r) && !before.contains(r)) {
        let name = slash(rel);
        let out = sandbox.exec(
            &["rm", "-f", "--", &name],
            None,
            std::time::Duration::from_secs(60),
        )?;
        if !out.success() {
            return Err(AgentError::Agent(format!(
                "cannot remove {name}: {}",
                out.stderr.text().trim()
            )));
        }
        restored.removed.push(name);
    }
    Ok(restored)
}

/// `current` with the test items of `original` instead of its own, or `None` if they are the
/// same already (or either file does not parse: a rebuild that does not parse fails anyway).
pub(crate) fn with_original_tests(current: &str, original: &str) -> Option<String> {
    let current_file = syn::parse_file(current).ok()?;
    let original_file = syn::parse_file(original).ok()?;
    if tests_of(&current_file) == tests_of(&original_file) {
        return None;
    }
    let code = syn::File {
        items: current_file
            .items
            .into_iter()
            .filter(|i| !is_test_item(i))
            .collect(),
        ..current_file
    };
    splice_tests(&prettyplease::unparse(&code), original).ok()
}

/// The test items of a file, formatted the same way whatever their spacing or comments.
fn tests_of(file: &syn::File) -> String {
    let items: Vec<Item> = file
        .items
        .iter()
        .filter(|i| is_test_item(i))
        .cloned()
        .collect();
    prettyplease::unparse(&syn::File {
        shebang: None,
        frontmatter: None,
        attrs: Vec::new(),
        items,
    })
}

fn files(root: &Path) -> Result<Vec<PathBuf>, AgentError> {
    let mut out = Vec::new();
    walk(root, Path::new(""), &mut out)?;
    Ok(out)
}

fn in_src(rel: &Path) -> bool {
    rel.starts_with("src")
}

fn slash(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "\
pub fn one() -> u8 { todo!() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn is_one() { assert_eq!(one(), 1); }
}
";

    #[test]
    fn untouched_tests_leave_the_file_alone() {
        let rebuild = "\
pub fn one() -> u8 {
    // the obvious answer
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_one() {
        assert_eq!(one(), 1);
    }
}
";
        assert_eq!(with_original_tests(rebuild, ORIGINAL), None);
    }

    #[test]
    fn weakened_tests_are_put_back() {
        let rebuild = "\
pub fn one() -> u8 { 2 }

#[cfg(test)]
mod tests {
    #[test]
    fn is_one() {}
}

#[test]
fn extra() {}
";
        let fixed = with_original_tests(rebuild, ORIGINAL).unwrap();
        assert!(fixed.contains("fn one() -> u8"));
        assert!(fixed.contains("assert_eq!(one(), 1)"));
        assert!(!fixed.contains("fn extra"));
        assert_eq!(fixed.matches("fn is_one").count(), 1);

        // Deleted tests come back too.
        let fixed = with_original_tests("pub fn one() -> u8 { 1 }\n", ORIGINAL).unwrap();
        assert!(fixed.contains("assert_eq!(one(), 1)"));
        // A rebuild that does not parse is left as it is.
        assert_eq!(with_original_tests("pub fn one( {", ORIGINAL), None);
    }

    #[test]
    fn summaries_name_what_was_restored() {
        let restored = Restored {
            files: vec!["Cargo.toml".into(), "src/lib.rs".into()],
            removed: vec!["build.rs".into()],
        };
        assert_eq!(
            restored.summary(),
            "restored Cargo.toml, src/lib.rs; removed build.rs"
        );
        assert!(Restored::default().summary().is_empty());
    }
}
