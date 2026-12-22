//! Running the hidden tests against a rebuild (SPEC.md §5.5, overfit).
//!
//! [`assemble`] copies the rebuild and puts each hidden test back where the split took it from:
//! its file, inside its inline modules. The text is inserted before the module's closing brace,
//! so the rest of the agent's file is left as it was. A module or file that is missing (the
//! split took all its tests) is created, with `use super::*;` in each new module.
//!
//! `cargo test` then runs it, with stderr into stdout so that each result follows the `Running`
//! line of its test binary. [`parse_test_output`] reads the results and [`hidden_results`] finds
//! each hidden test's: by binary (the library's unit tests, or the file under `tests/`) and name
//! (the file's module path, its inline modules, and its function name; for a macro such as
//! `proptest!`, every function it declares).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use molde_extract::{HiddenManifest, HiddenTest, TestGroup};
use proc_macro2::{TokenStream, TokenTree};
use serde::{Deserialize, Serialize};
use syn::Item;

use crate::{ClassifyError, read, write};

/// Copies the rebuild in `rebuild` into `out`, which must not exist, and puts the hidden tests
/// of `manifest` back into it.
pub fn assemble(
    rebuild: &Path,
    manifest: &HiddenManifest,
    out: &Path,
) -> Result<(), ClassifyError> {
    copy_dir(rebuild, out)?;
    let mut by_file: BTreeMap<&Path, Vec<&HiddenTest>> = BTreeMap::new();
    for test in &manifest.tests {
        by_file.entry(&test.file).or_default().push(test);
    }
    for (file, tests) in by_file {
        let path = out.join(file);
        let mut text = if path.is_file() {
            read(&path)?
        } else {
            new_test_file(out, file)?
        };
        for test in tests {
            text = insert(&text, &test.module, &test.source).map_err(|message| {
                ClassifyError::Insert {
                    id: test.id.clone(),
                    file: file.to_path_buf(),
                    message,
                }
            })?;
        }
        write(&path, &text)?;
    }
    Ok(())
}

/// Copies the crate in `krate` into `out`, which must not exist, with `text` as its integration
/// test `file` (`tests/name.rs`), replacing one of the same name. Returns what the file starts
/// with before `text`: in edition 2015, the library's `extern crate`.
pub fn with_test_file(
    krate: &Path,
    file: &Path,
    text: &str,
    out: &Path,
) -> Result<String, ClassifyError> {
    copy_dir(krate, out)?;
    let start = new_test_file(out, file)?;
    write(&out.join(file), &(start.clone() + text))?;
    Ok(start)
}

/// The library's name in Rust paths, from the manifest of the crate in `root`.
pub fn crate_lib_name(root: &Path) -> Result<String, ClassifyError> {
    let path = root.join("Cargo.toml");
    let bad = |message: String| ClassifyError::Manifest {
        path: path.clone(),
        message,
    };
    let manifest: toml::Table = read(&path)?
        .parse()
        .map_err(|e: toml::de::Error| bad(e.to_string()))?;
    lib_name(&manifest).ok_or_else(|| bad("it names no package".to_owned()))
}

/// The start of a test file of molde's, registered in `Cargo.toml` if the crate does not discover
/// its tests and does not name it.
fn new_test_file(root: &Path, file: &Path) -> Result<String, ClassifyError> {
    let path = root.join("Cargo.toml");
    let mut manifest: toml::Table =
        read(&path)?
            .parse()
            .map_err(|e: toml::de::Error| ClassifyError::Manifest {
                path: path.clone(),
                message: e.to_string(),
            })?;
    let package = manifest.get("package").and_then(toml::Value::as_table);
    let discovers = package
        .and_then(|p| p.get("autotests"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);
    let edition_2015 = package
        .and_then(|p| p.get("edition"))
        .and_then(toml::Value::as_str)
        .is_none_or(|e| e == "2015");
    let lib = lib_name(&manifest);
    if file.starts_with("tests") && !discovers {
        let mut target = toml::Table::new();
        let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned());
        target.insert("name".into(), toml::Value::String(stem.unwrap_or_default()));
        let at = toml::Value::String(file.to_string_lossy().replace('\\', "/"));
        target.insert("path".into(), at.clone());
        if let toml::Value::Array(targets) = manifest
            .entry("test")
            .or_insert_with(|| toml::Value::Array(Vec::new()))
            && !targets.iter().any(|t| t.get("path") == Some(&at))
        {
            targets.push(toml::Value::Table(target));
        }
        let text = toml::to_string(&manifest).map_err(|e| ClassifyError::Manifest {
            path: path.clone(),
            message: e.to_string(),
        })?;
        write(&path, &text)?;
    }
    Ok(match lib {
        Some(name) if edition_2015 && file.starts_with("tests") => {
            format!("extern crate {name};\n")
        }
        _ => String::new(),
    })
}

/// The library's name in Rust paths.
fn lib_name(manifest: &toml::Table) -> Option<String> {
    let named = manifest
        .get("lib")
        .and_then(|l| l.get("name"))
        .and_then(toml::Value::as_str);
    let package = manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str);
    named.or(package).map(|n| n.replace('-', "_"))
}

/// The library's root file in the crate at `root`: `[lib] path`, or `src/lib.rs`.
pub fn lib_root(root: &Path) -> PathBuf {
    let path = root.join("Cargo.toml");
    let manifest: Option<toml::Table> = fs::read_to_string(path).ok().and_then(|t| t.parse().ok());
    manifest
        .as_ref()
        .and_then(|m| m.get("lib"))
        .and_then(|l| l.get("path"))
        .and_then(toml::Value::as_str)
        .map_or_else(|| PathBuf::from("src/lib.rs"), PathBuf::from)
}

/// `text` with `item` at the end of the inline module `module` (a path of names; empty for the
/// file's top level), creating the modules it lacks.
fn insert(text: &str, module: &[String], item: &str) -> Result<String, String> {
    let file = syn::parse_file(text).map_err(|e| e.to_string())?;
    let mut items = &file.items;
    let mut depth = 0;
    let mut at = text.len();
    for name in module {
        let found = items.iter().find_map(|item| match item {
            Item::Mod(m) if m.ident == name => {
                m.content.as_ref().map(|(brace, items)| (brace, items))
            }
            _ => None,
        });
        let Some((brace, inner)) = found else { break };
        let close = brace.span.close().start();
        at = offset(text, close.line, close.column)
            .ok_or_else(|| format!("no position {}:{} in the file", close.line, close.column))?;
        items = inner;
        depth += 1;
    }
    // Before the indentation of a closing brace on its own line.
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    if text[line_start..at].trim().is_empty() {
        at = line_start;
    }
    let mut snippet = item.trim_end().to_owned();
    for name in module[depth..].iter().rev() {
        snippet = format!("#[cfg(test)]\nmod {name} {{\n    use super::*;\n\n{snippet}\n}}");
    }
    let mut out = String::with_capacity(text.len() + snippet.len() + 4);
    out.push_str(&text[..at]);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str(&snippet);
    out.push('\n');
    out.push_str(&text[at..]);
    Ok(out)
}

/// The byte offset of a line (from 1) and column (in characters, from 0).
fn offset(text: &str, line: usize, column: usize) -> Option<usize> {
    let mut start = 0;
    for _ in 1..line {
        start += text[start..].find('\n')? + 1;
    }
    let rest = &text[start..];
    let within = rest
        .char_indices()
        .nth(column)
        .map_or(rest.len(), |(i, _)| i);
    Some(start + within)
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), ClassifyError> {
    let err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| ClassifyError::Read { path, source }
    };
    fs::create_dir_all(to).map_err(|source| ClassifyError::Write {
        path: to.to_path_buf(),
        source,
    })?;
    for entry in fs::read_dir(from).map_err(err(from))? {
        let entry = entry.map_err(err(from))?;
        let name = entry.file_name();
        if name == "target" {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type().map_err(err(&path))?;
        if kind.is_dir() {
            copy_dir(&path, &to.join(&name))?;
        } else if kind.is_file() {
            fs::copy(&path, to.join(&name)).map_err(|source| ClassifyError::Write {
                path: to.join(&name),
                source,
            })?;
        }
    }
    Ok(())
}

/// A test binary of `cargo test`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binary {
    /// The library's unit tests.
    Lib,
    /// The integration test built from this file.
    Test(PathBuf),
    /// Anything else (doctests, binaries).
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineOutcome {
    Ok,
    Failed,
    Ignored,
}

/// One `test name ... ok` line, with the binary it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestLine {
    pub binary: Binary,
    pub name: String,
    pub outcome: LineOutcome,
}

/// The test results in the output of `cargo test` with stderr into stdout.
pub fn parse_test_output(text: &str) -> Vec<TestLine> {
    let mut binary = Binary::Other;
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Running ") {
            let source = rest.split(" (").next().unwrap_or(rest).trim();
            binary = match source.strip_prefix("unittests ") {
                Some(file) if file.starts_with("src/bin") || file.ends_with("main.rs") => {
                    Binary::Other
                }
                Some(_) => Binary::Lib,
                None => Binary::Test(PathBuf::from(source)),
            };
        } else if line.starts_with("Doc-tests ") {
            binary = Binary::Other;
        } else if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, result)) = rest.split_once(" ... ")
        {
            let outcome = if result.starts_with("ok") {
                LineOutcome::Ok
            } else if result.starts_with("FAILED") {
                LineOutcome::Failed
            } else if result.starts_with("ignored") {
                LineOutcome::Ignored
            } else {
                continue;
            };
            let name = name.split(" - should panic").next().unwrap_or(name);
            out.push(TestLine {
                binary: binary.clone(),
                name: name.trim().to_owned(),
                outcome,
            });
        }
    }
    out
}

/// Where a hidden test's results show up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub binary: Binary,
    /// Full names, one per test function: `parse::tests::rejects_empty`.
    pub names: Vec<String>,
    /// The same, without the file's module path, for a file whose path does not give it.
    pub tails: Vec<String>,
}

/// Where `test`'s results show up, in a crate whose library root is `lib_root`.
pub fn expected(test: &HiddenTest, lib_root: &Path) -> Expected {
    let fns = test_fns(&test.source);
    let (binary, file_module) = match test.group {
        TestGroup::Unit => (Binary::Lib, file_module(&test.file, lib_root)),
        TestGroup::Integration | TestGroup::Doctest => {
            (Binary::Test(test.file.clone()), Vec::new())
        }
    };
    let join = |prefix: &[String], name: &str| {
        prefix
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name))
            .collect::<Vec<_>>()
            .join("::")
    };
    let full: Vec<String> = file_module.iter().chain(&test.module).cloned().collect();
    Expected {
        binary,
        names: fns.iter().map(|f| join(&full, f)).collect(),
        tails: fns.iter().map(|f| join(&test.module, f)).collect(),
    }
}

/// The module path of a library file: `[]` for the root, `[parse]` for `src/parse.rs` or
/// `src/parse/mod.rs`. `#[path]` attributes are not followed.
fn file_module(file: &Path, lib_root: &Path) -> Vec<String> {
    if file == lib_root {
        return Vec::new();
    }
    let dir = lib_root.parent().unwrap_or(Path::new(""));
    let rel = file.strip_prefix(dir).unwrap_or(file);
    let mut parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if let Some(last) = parts.pop() {
        let stem = last.strip_suffix(".rs").unwrap_or(&last).to_owned();
        if stem != "mod" {
            parts.push(stem);
        }
    }
    parts
}

/// The test functions an item declares: its name for a function, every `fn` name inside a macro.
fn test_fns(source: &str) -> Vec<String> {
    match syn::parse_str::<Item>(source) {
        Ok(Item::Fn(f)) => vec![f.sig.ident.to_string()],
        Ok(Item::Macro(m)) => {
            let mut out = Vec::new();
            fn_names(m.mac.tokens, &mut out);
            out
        }
        _ => Vec::new(),
    }
}

fn fn_names(tokens: TokenStream, out: &mut Vec<String>) {
    let mut after_fn = false;
    for tree in tokens {
        match tree {
            TokenTree::Ident(ident) => {
                if after_fn {
                    out.push(ident.to_string());
                }
                after_fn = ident == "fn";
            }
            TokenTree::Group(group) => {
                fn_names(group.stream(), out);
                after_fn = false;
            }
            _ => after_fn = false,
        }
    }
}

/// How a hidden test did against a rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenOutcome {
    Passed,
    Failed,
    Ignored,
    /// The run timed out before it reported this test: a hang counts as a failure.
    TimedOut,
    /// Not in the output. Not evidence either way.
    NotFound,
}

impl HiddenOutcome {
    /// Whether the rebuild failed this hidden test.
    pub fn is_failure(self) -> bool {
        matches!(self, HiddenOutcome::Failed | HiddenOutcome::TimedOut)
    }
}

/// The outcome of each test in `tests`, read from `lines`. `timed_out`: the run did not end.
pub fn hidden_results(
    tests: &[Expected],
    lines: &[TestLine],
    timed_out: bool,
) -> Vec<HiddenOutcome> {
    tests
        .iter()
        .map(|expected| {
            let in_binary: Vec<&TestLine> = lines
                .iter()
                .filter(|l| match (&l.binary, &expected.binary) {
                    (Binary::Lib, Binary::Lib) => true,
                    (Binary::Test(a), Binary::Test(b)) => a == b,
                    _ => false,
                })
                .collect();
            let mut matched: Vec<&TestLine> = in_binary
                .iter()
                .copied()
                .filter(|l| expected.names.contains(&l.name))
                .collect();
            if matched.is_empty() {
                // A file whose module path is not its file path: a unique suffix will do.
                for tail in &expected.tails {
                    let suffix = format!("::{tail}");
                    let hits: Vec<&TestLine> = in_binary
                        .iter()
                        .copied()
                        .filter(|l| l.name == *tail || l.name.ends_with(&suffix))
                        .collect();
                    if hits.len() == 1 {
                        matched.extend(hits);
                    }
                }
            }
            if matched.is_empty() {
                return if timed_out {
                    HiddenOutcome::TimedOut
                } else {
                    HiddenOutcome::NotFound
                };
            }
            if matched.iter().any(|l| l.outcome == LineOutcome::Failed) {
                HiddenOutcome::Failed
            } else if matched.iter().all(|l| l.outcome == LineOutcome::Ignored) {
                HiddenOutcome::Ignored
            } else if timed_out && matched.len() < expected.names.len() {
                HiddenOutcome::TimedOut
            } else {
                HiddenOutcome::Passed
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden(id: &str, group: TestGroup, file: &str, module: &[&str], source: &str) -> HiddenTest {
        HiddenTest {
            id: id.to_owned(),
            group,
            file: PathBuf::from(file),
            module: module.iter().map(|s| (*s).to_owned()).collect(),
            source: source.to_owned(),
        }
    }

    #[test]
    fn tests_go_back_into_their_modules() {
        let text = "\
pub fn f() -> u8 { 1 }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible() { assert_eq!(f(), 1); }

    mod inner {
        // é, to count characters, not bytes
    }
}
";
        let one = insert(text, &["tests".into()], "#[test]\nfn hidden() {}").unwrap();
        assert!(one.starts_with(&text[..text.find("\n    mod inner").unwrap()]));
        let file = syn::parse_file(&one).unwrap();
        let Item::Mod(m) = &file.items[1] else {
            panic!()
        };
        let names: Vec<String> = m
            .content
            .as_ref()
            .unwrap()
            .1
            .iter()
            .map(|i| match i {
                Item::Fn(f) => f.sig.ident.to_string(),
                Item::Mod(m) => m.ident.to_string(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(names, ["", "visible", "inner", "hidden"]);

        let deep = insert(text, &["tests".into(), "inner".into()], "fn deep() {}").unwrap();
        assert!(
            deep.contains("// é, to count characters, not bytes\n\nfn deep() {}\n    }"),
            "{deep}"
        );

        let created = insert(text, &["tests".into(), "more".into()], "fn new() {}").unwrap();
        assert!(created.contains("#[cfg(test)]\nmod more {\n    use super::*;\n\nfn new() {}\n}"));
        syn::parse_file(&created).unwrap();

        let top = insert("use x::y;", &[], "#[test]\nfn t() {}").unwrap();
        assert_eq!(top, "use x::y;\n\n#[test]\nfn t() {}\n");
    }

    #[test]
    fn assembling_a_rebuild_with_its_hidden_tests() {
        let dir = tempfile::tempdir().unwrap();
        let rebuild = dir.path().join("r00");
        fs::create_dir_all(rebuild.join("src")).unwrap();
        fs::create_dir_all(rebuild.join("target/debug")).unwrap();
        fs::write(
            rebuild.join("Cargo.toml"),
            "[package]\nname = \"demo-crate\"\nversion = \"0.1.0\"\nautotests = false\n",
        )
        .unwrap();
        fs::write(
            rebuild.join("src/lib.rs"),
            "pub fn f() {}\n#[cfg(test)]\nmod tests {}\n",
        )
        .unwrap();
        let manifest = HiddenManifest {
            schema_version: 1,
            seed: 0,
            hidden_ratio: 0.5,
            obfuscated: false,
            tests: vec![
                hidden(
                    "crate::tests::a",
                    TestGroup::Unit,
                    "src/lib.rs",
                    &["tests"],
                    "#[test]\nfn a() {}",
                ),
                hidden(
                    "crate::f#0",
                    TestGroup::Doctest,
                    "tests/molde_doctests.rs",
                    &[],
                    "#[test]\nfn doctest_f_0() { demo_crate::f(); }",
                ),
            ],
        };
        let out = dir.path().join("check");
        assemble(&rebuild, &manifest, &out).unwrap();
        assert!(!out.join("target").exists());
        let lib = fs::read_to_string(out.join("src/lib.rs")).unwrap();
        assert!(
            lib.contains("mod tests {\n\n#[test]\nfn a() {}\n}"),
            "{lib}"
        );
        let doctests = fs::read_to_string(out.join("tests/molde_doctests.rs")).unwrap();
        // Edition 2015: the library is an extern crate.
        assert!(
            doctests.starts_with("extern crate demo_crate;\n"),
            "{doctests}"
        );
        let cargo = fs::read_to_string(out.join("Cargo.toml")).unwrap();
        assert!(
            cargo.contains("path = \"tests/molde_doctests.rs\""),
            "{cargo}"
        );
        // The rebuild itself is left alone.
        assert!(!rebuild.join("tests").exists());
    }

    const OUTPUT: &str = "\
   Compiling demo v0.1.0
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.50s
     Running unittests src/lib.rs (target/debug/deps/demo-1234)

running 4 tests
test tests::visible ... ok
test parse::tests::hidden ... FAILED
test tests::panics - should panic ... ok
test tests::slow ... ignored, takes long

failures:

---- parse::tests::hidden stdout ----
thread 'parse::tests::hidden' panicked
test result: FAILED. 2 passed; 1 failed; 1 ignored

     Running tests/api.rs (target/debug/deps/api-5678)

running 1 test
test hidden ... ok

   Doc-tests demo

running 1 test
test src/lib.rs - f (line 3) ... ok
";

    #[test]
    fn reading_cargo_test_output() {
        let lines = parse_test_output(OUTPUT);
        let got: Vec<(Binary, &str, LineOutcome)> = lines
            .iter()
            .map(|l| (l.binary.clone(), l.name.as_str(), l.outcome))
            .collect();
        assert_eq!(
            got,
            [
                (Binary::Lib, "tests::visible", LineOutcome::Ok),
                (Binary::Lib, "parse::tests::hidden", LineOutcome::Failed),
                (Binary::Lib, "tests::panics", LineOutcome::Ok),
                (Binary::Lib, "tests::slow", LineOutcome::Ignored),
                (
                    Binary::Test("tests/api.rs".into()),
                    "hidden",
                    LineOutcome::Ok
                ),
                (Binary::Other, "src/lib.rs - f (line 3)", LineOutcome::Ok),
            ]
        );
    }

    #[test]
    fn finding_each_hidden_test() {
        let lib = Path::new("src/lib.rs");
        let tests = [
            hidden(
                "crate::parse::tests::hidden",
                TestGroup::Unit,
                "src/parse.rs",
                &["tests"],
                "#[test]\nfn hidden() {}",
            ),
            hidden(
                "crate::tests::visible",
                TestGroup::Unit,
                "src/lib.rs",
                &["tests"],
                "#[test]\nfn visible() {}",
            ),
            hidden(
                "tests/api.rs::hidden",
                TestGroup::Integration,
                "tests/api.rs",
                &[],
                "#[test]\nfn hidden() {}",
            ),
            hidden(
                "crate::tests::slow",
                TestGroup::Unit,
                "src/lib.rs",
                &["tests"],
                "#[test]\n#[ignore]\nfn slow() {}",
            ),
            hidden(
                "crate::tests::proptest!#0",
                TestGroup::Unit,
                "src/lib.rs",
                &["tests"],
                "proptest! { #[test] fn visible(x in 0..3u8) {} #[test] fn panics(x in 0..3u8) {} }",
            ),
            hidden(
                "crate::tests::gone",
                TestGroup::Unit,
                "src/lib.rs",
                &["tests"],
                "#[test]\nfn gone() {}",
            ),
            // Declared in src/weird.rs behind `#[path]`, as module `other`.
            hidden(
                "crate::other::tests::odd",
                TestGroup::Unit,
                "src/weird.rs",
                &["tests"],
                "#[test]\nfn odd() {}",
            ),
        ];
        let expected: Vec<Expected> = tests.iter().map(|t| expected(t, lib)).collect();
        assert_eq!(expected[0].names, ["parse::tests::hidden"]);
        assert_eq!(expected[4].names, ["tests::visible", "tests::panics"]);
        let mut lines = parse_test_output(OUTPUT);
        lines.push(TestLine {
            binary: Binary::Lib,
            name: "other::tests::odd".into(),
            outcome: LineOutcome::Ok,
        });
        let outcomes = hidden_results(&expected, &lines, false);
        use HiddenOutcome::*;
        assert_eq!(
            outcomes,
            [Failed, Passed, Passed, Ignored, Passed, NotFound, Passed]
        );
        let outcomes = hidden_results(&expected, &lines, true);
        assert_eq!(outcomes[5], TimedOut);
    }

    #[test]
    fn module_paths_of_library_files() {
        let lib = Path::new("src/lib.rs");
        assert!(file_module(lib, lib).is_empty());
        assert_eq!(file_module(Path::new("src/a.rs"), lib), ["a"]);
        assert_eq!(file_module(Path::new("src/a/mod.rs"), lib), ["a"]);
        assert_eq!(file_module(Path::new("src/a/b.rs"), lib), ["a", "b"]);
    }
}
