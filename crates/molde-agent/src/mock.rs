//! `MockAgent`: replays pre-written rebuilds, so molde's own tests need no LLM (SPEC.md §5.3, §11).

use std::fs;
use std::path::{Path, PathBuf};

use molde_sandbox::Sandbox;
use syn::{Attribute, Item};

use crate::{AgentBackend, AgentError, RebuildOutcome, RebuildTask, verify};

/// Where a target keeps its pre-written rebuilds: `<target>/rebuilds/<name>/`.
pub const REBUILDS_DIR: &str = "rebuilds";

/// Serves the pre-written rebuilds in a directory, one per rebuild: rebuild `rNN` gets the
/// `NN`-th subdirectory in name order.
///
/// A pre-written rebuild holds the files an agent would have rewritten (`src/lib.rs`, ...),
/// **without tests**. Each file replaces the workspace's, and the tests of the workspace's file
/// (items under `#[cfg(test)]` or `#[test]`) are appended to it. So one rebuild fits every
/// blindness level and every test split, as an agent's would. It does not fit an obfuscated
/// crate, whose names differ.
#[derive(Debug, Clone)]
pub struct MockAgent {
    dir: PathBuf,
}

impl MockAgent {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The pre-written rebuilds, in the order rebuilds get them.
    pub fn rebuilds(&self) -> Result<Vec<PathBuf>, AgentError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(io(&self.dir, source)),
        };
        let mut dirs = Vec::new();
        for entry in entries {
            let path = entry.map_err(|e| io(&self.dir, e))?.path();
            if path.is_dir() {
                dirs.push(path);
            }
        }
        dirs.sort();
        Ok(dirs)
    }
}

impl AgentBackend for MockAgent {
    fn name(&self) -> &str {
        "mock"
    }

    fn rebuild(
        &self,
        task: &RebuildTask,
        sandbox: &mut Sandbox,
    ) -> Result<RebuildOutcome, AgentError> {
        let rebuilds = self.rebuilds()?;
        let index = task.id.index();
        let Some(source) = rebuilds.get(index as usize) else {
            return Err(AgentError::NoRebuild {
                index,
                dir: self.dir.clone(),
                available: rebuilds.len(),
            });
        };
        // The workspace as the agent found it, to take its tests from.
        let found = tempfile::tempdir().map_err(|e| io(Path::new("tempdir"), e))?;
        sandbox.export(found.path())?;

        let mut files = Vec::new();
        walk(source, Path::new(""), &mut files)?;
        for rel in &files {
            let path = source.join(rel);
            let mut text = fs::read_to_string(&path).map_err(|e| io(&path, e))?;
            let existing = found.path().join(rel);
            if rel.extension().is_some_and(|e| e == "rs") && existing.is_file() {
                let current = fs::read_to_string(&existing).map_err(|e| io(&existing, e))?;
                text = splice_tests(&text, &current).map_err(|message| AgentError::Parse {
                    path: rel.clone(),
                    message,
                })?;
            }
            let rel = rel.to_str().ok_or_else(|| AgentError::Parse {
                path: rel.clone(),
                message: "not UTF-8".into(),
            })?;
            sandbox.write_file(rel, text.as_bytes())?;
        }

        let verification = verify(sandbox, task.test_timeout)?;
        let name = source
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        Ok(RebuildOutcome {
            status: verification.status,
            turns: 0,
            tokens: None,
            cost_usd: Some(0.0),
            summary: format!("replayed {name}\n{}", verification.summary)
                .trim()
                .to_owned(),
        })
    }
}

/// `rebuild` followed by the tests of `current`: its items under `#[cfg(test)]` or `#[test]`.
pub fn splice_tests(rebuild: &str, current: &str) -> Result<String, String> {
    let file = syn::parse_file(current).map_err(|e| e.to_string())?;
    let tests: Vec<Item> = file.items.into_iter().filter(is_test_item).collect();
    let mut out = rebuild.trim_end().to_owned();
    out.push('\n');
    if !tests.is_empty() {
        let tests = syn::File {
            shebang: None,
            frontmatter: None,
            attrs: Vec::new(),
            items: tests,
        };
        out.push('\n');
        out.push_str(&prettyplease::unparse(&tests));
    }
    Ok(out)
}

fn is_test_item(item: &Item) -> bool {
    let attrs: &[Attribute] = match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    };
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Ident>().is_ok_and(|i| i == "test"))
    })
}

fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), AgentError> {
    let dir = root.join(rel);
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .map_err(|e| io(&dir, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io(&dir, e))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let inner = rel.join(entry.file_name());
        let kind = entry.file_type().map_err(|e| io(&entry.path(), e))?;
        if kind.is_dir() {
            walk(root, &inner, out)?;
        } else if kind.is_file() {
            out.push(inner);
        }
    }
    Ok(())
}

fn io(path: &Path, source: std::io::Error) -> AgentError {
    AgentError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workspace_tests_follow_the_rebuild() {
        let rebuild = "pub fn one() -> u8 {\n    1\n}\n";
        let current = "\
pub fn one() -> u8 { todo!() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn is_one() { assert_eq!(one(), 1); }
}

#[test]
fn top_level() {}

#[cfg(feature = \"x\")]
fn not_a_test() {}
";
        let spliced = splice_tests(rebuild, current).unwrap();
        assert!(spliced.starts_with(rebuild));
        assert!(spliced.contains("mod tests"));
        assert!(spliced.contains("fn is_one()"));
        assert!(spliced.contains("fn top_level()"));
        assert!(!spliced.contains("todo!()"));
        assert!(!spliced.contains("not_a_test"));
        syn::parse_file(&spliced).unwrap();

        assert_eq!(
            splice_tests(rebuild, "pub fn one() -> u8 { todo!() }").unwrap(),
            rebuild
        );
        assert!(splice_tests(rebuild, "fn (").is_err());
    }
}
