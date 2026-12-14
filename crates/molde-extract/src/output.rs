//! Writing the blank crate to disk (SPEC §5.1.3–4).
//!
//! The blank crate holds:
//! - `Cargo.toml`, rewritten: no `[lints]`, no binaries, examples or benches, an empty
//!   `[workspace]` so it builds on its own wherever it is, and below L2 no crate-level prose
//!   (`description`, `readme`, `keywords`, ...);
//! - `Cargo.lock`, if the target has one;
//! - the library's modules, blanked and stripped;
//! - the non-Rust files next to them (data for `include_str!` and the like), except Markdown: it
//!   only ever feeds `#[doc = include_str!(...)]`, which the blank crate drops;
//! - `tests/`, with comments and docs stripped;
//! - the build script, if any, stripped the same way;
//! - at L2, the README.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use molde_core::config::Blindness;

use crate::ExtractError;
use crate::blank::{FnChange, plan};
use crate::glob::FnFilter;
use crate::rewrite::{FileRole, rewrite_file};
use crate::select::{Target, select};
use crate::source::CrateSource;

/// What to blank, and how much the agent sees.
#[derive(Debug, Clone)]
pub struct BlankOptions {
    pub filter: FnFilter,
    pub blindness: Blindness,
}

/// What [`blank_crate`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlankCrate {
    pub targets: Vec<Target>,
    /// Every function whose body was blanked or kept for a reason, or that was deleted.
    pub changes: Vec<FnChange>,
}

/// Package keys that describe the crate in prose. The agent sees them only at L2, with the README.
const PROSE_KEYS: &[&str] = &[
    "description",
    "documentation",
    "homepage",
    "repository",
    "readme",
    "keywords",
    "categories",
];

/// Builds the blank crate of the target in `root` into `out`, which must not exist or be empty.
pub fn blank_crate(
    root: &Path,
    out: &Path,
    options: &BlankOptions,
) -> Result<BlankCrate, ExtractError> {
    let source = CrateSource::load(root)?;
    let targets = select(&source, &options.filter);
    let plan = plan(&source, &targets);
    prepare_output(out)?;
    let level = options.blindness;

    // Library files, each with the role of the first module it holds.
    let mut files: BTreeMap<PathBuf, FileRole> = BTreeMap::new();
    for (i, module) in source.modules().iter().enumerate() {
        files.entry(module.file.clone()).or_insert(FileRole {
            lib_root: i == 0,
            public: module.is_pub,
            test: module.cfg_test,
        });
    }
    for (path, role) in &files {
        let mut file = parse(root, path)?;
        rewrite_file(&mut file, path, *role, Some(&plan), level);
        write(out, path, &print(file))?;
    }

    // Data files next to the library sources.
    let lib_dir = source
        .modules()
        .first()
        .and_then(|m| m.file.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    if !lib_dir.as_os_str().is_empty() {
        for path in walk(root, &lib_dir)? {
            let rust_or_docs = path.extension().is_some_and(|e| e == "rs" || e == "md");
            if !rust_or_docs && !files.contains_key(&path) {
                copy(root, out, &path)?;
            }
        }
    }

    // Integration tests: every file, Rust sources stripped.
    let test_role = FileRole {
        lib_root: false,
        public: false,
        test: true,
    };
    let tests_dir = PathBuf::from("tests");
    if root.join(&tests_dir).is_dir() {
        for path in walk(root, &tests_dir)? {
            if path.extension().is_some_and(|e| e == "rs") {
                let mut file = parse(root, &path)?;
                rewrite_file(&mut file, &path, test_role, None, level);
                write(out, &path, &print(file))?;
            } else {
                copy(root, out, &path)?;
            }
        }
    }

    let manifest_path = PathBuf::from("Cargo.toml");
    let mut manifest = read_manifest(root, &manifest_path)?;
    if let Some(build) = build_script(root, &manifest) {
        let mut file = parse(root, &build)?;
        rewrite_file(&mut file, &build, test_role, None, Blindness::L0);
        write(out, &build, &print(file))?;
    }
    if level == Blindness::L2
        && let Some(readme) = readme(root, &manifest)
    {
        copy(root, out, &readme)?;
    }
    rewrite_manifest(&mut manifest, level);
    write(
        out,
        &manifest_path,
        &manifest_text(manifest, &manifest_path)?,
    )?;
    let lock = PathBuf::from("Cargo.lock");
    if root.join(&lock).is_file() {
        copy(root, out, &lock)?;
    }

    Ok(BlankCrate {
        targets,
        changes: plan.changes,
    })
}

/// Prints a file with `prettyplease`, with a blank line between top-level items (except between
/// consecutive `use` or `mod name;` lines), which `prettyplease` alone does not add.
pub(crate) fn print(mut file: syn::File) -> String {
    let items = std::mem::take(&mut file.items);
    let mut out = prettyplease::unparse(&file);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let group = |item: &syn::Item| match item {
        syn::Item::Use(_) => 1,
        syn::Item::Mod(m) if m.content.is_none() => 2,
        syn::Item::ExternCrate(_) => 3,
        _ => 0,
    };
    let mut previous = None;
    for item in items {
        let kind = group(&item);
        if !out.is_empty() && !(kind != 0 && previous == Some(kind)) {
            out.push('\n');
        }
        previous = Some(kind);
        let mut single: syn::File = syn::parse_quote!();
        single.items.push(item);
        out.push_str(&prettyplease::unparse(&single));
    }
    out
}

fn prepare_output(out: &Path) -> Result<(), ExtractError> {
    let io = |source| ExtractError::Io {
        path: out.to_path_buf(),
        source,
    };
    if out.exists() && fs::read_dir(out).map_err(io)?.next().is_some() {
        return Err(ExtractError::OutputNotEmpty {
            path: out.to_path_buf(),
        });
    }
    fs::create_dir_all(out).map_err(io)
}

fn parse(root: &Path, path: &Path) -> Result<syn::File, ExtractError> {
    let full = root.join(path);
    let text =
        fs::read_to_string(&full).map_err(|source| ExtractError::Io { path: full, source })?;
    syn::parse_file(&text).map_err(|source| {
        let start = source.span().start();
        ExtractError::Parse {
            path: path.to_path_buf(),
            line: start.line,
            column: start.column + 1,
            source,
        }
    })
}

fn write(out: &Path, path: &Path, text: &str) -> Result<(), ExtractError> {
    let full = out.join(path);
    let io = |source| ExtractError::Io {
        path: full.clone(),
        source,
    };
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    fs::write(&full, text).map_err(io)
}

fn copy(root: &Path, out: &Path, path: &Path) -> Result<(), ExtractError> {
    let target = out.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|source| ExtractError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::copy(root.join(path), &target)
        .map(|_| ())
        .map_err(|source| ExtractError::Io {
            path: root.join(path),
            source,
        })
}

/// Every file under `dir` (relative to `root`), as paths relative to `root`, sorted.
fn walk(root: &Path, dir: &Path) -> Result<Vec<PathBuf>, ExtractError> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let full = root.join(&dir);
        let entries = fs::read_dir(&full).map_err(|source| ExtractError::Io {
            path: full.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| ExtractError::Io {
                path: full.clone(),
                source,
            })?;
            let path = dir.join(entry.file_name());
            if entry.path().is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn read_manifest(root: &Path, path: &Path) -> Result<toml::Table, ExtractError> {
    let full = root.join(path);
    let text =
        fs::read_to_string(&full).map_err(|source| ExtractError::Io { path: full, source })?;
    text.parse()
        .map_err(|e: toml::de::Error| ExtractError::Manifest {
            path: path.to_path_buf(),
            message: e.to_string(),
        })
}

fn package(manifest: &toml::Table) -> Option<&toml::Table> {
    manifest.get("package").and_then(toml::Value::as_table)
}

/// `package.build`, or `build.rs` if it exists and the manifest does not turn it off.
fn build_script(root: &Path, manifest: &toml::Table) -> Option<PathBuf> {
    match package(manifest).and_then(|p| p.get("build")) {
        Some(toml::Value::String(path)) => Some(PathBuf::from(path)),
        Some(_) => None,
        None => Some(PathBuf::from("build.rs")).filter(|p| root.join(p).is_file()),
    }
}

/// `package.readme`, or `README.md` if it exists and the manifest does not turn it off.
fn readme(root: &Path, manifest: &toml::Table) -> Option<PathBuf> {
    let path = match package(manifest).and_then(|p| p.get("readme")) {
        Some(toml::Value::String(path)) => PathBuf::from(path),
        Some(toml::Value::Boolean(false)) => return None,
        _ => PathBuf::from("README.md"),
    };
    root.join(&path).is_file().then_some(path)
}

/// The manifest as TOML, `[package]` first.
fn manifest_text(mut manifest: toml::Table, path: &Path) -> Result<String, ExtractError> {
    let error = |e: toml::ser::Error| ExtractError::Manifest {
        path: path.to_path_buf(),
        message: e.to_string(),
    };
    let mut first = toml::Table::new();
    if let Some(package) = manifest.remove("package") {
        first.insert("package".to_owned(), package);
    }
    let head = toml::to_string(&first).map_err(error)?;
    let rest = toml::to_string(&manifest).map_err(error)?;
    Ok(format!("{head}\n{rest}"))
}

fn rewrite_manifest(manifest: &mut toml::Table, level: Blindness) {
    for key in ["lints", "bin", "example", "bench"] {
        manifest.remove(key);
    }
    manifest.insert(
        "workspace".to_owned(),
        toml::Value::Table(toml::Table::new()),
    );
    if let Some(toml::Value::Table(package)) = manifest.get_mut("package") {
        for key in ["autobins", "autoexamples", "autobenches"] {
            package.insert(key.to_owned(), toml::Value::Boolean(false));
        }
        if level != Blindness::L2 {
            for key in PROSE_KEYS {
                package.remove(*key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(text: &str, level: Blindness) -> String {
        let mut manifest: toml::Table = text.parse().unwrap();
        rewrite_manifest(&mut manifest, level);
        toml::to_string(&manifest).unwrap()
    }

    const MANIFEST: &str = r#"
[package]
name = "demo"
version = "0.1.0"
description = "Does things"
readme = "README.md"
keywords = ["a"]

[lints.rust]
missing_docs = "deny"

[[bin]]
name = "demo"
path = "src/main.rs"

[[example]]
name = "show"

[dependencies]
serde = "1"

[[test]]
name = "it"
"#;

    #[test]
    fn manifest_keeps_what_builds_the_library_and_its_tests() {
        let out = manifest(MANIFEST, Blindness::L0);
        let table: toml::Table = out.parse().unwrap();
        assert!(table.contains_key("dependencies"));
        assert!(table.contains_key("test"));
        assert!(table["workspace"].as_table().unwrap().is_empty());
        for gone in ["lints", "bin", "example", "bench"] {
            assert!(!table.contains_key(gone), "{gone}");
        }
        let package = table["package"].as_table().unwrap();
        assert_eq!(package["name"].as_str(), Some("demo"));
        assert_eq!(package["autobins"].as_bool(), Some(false));
        assert!(!package.contains_key("description"));
        assert!(!package.contains_key("readme"));
    }

    #[test]
    fn manifest_text_starts_with_the_package() {
        let table: toml::Table = MANIFEST.parse().unwrap();
        let text = manifest_text(table, Path::new("Cargo.toml")).unwrap();
        assert!(text.starts_with("[package]"), "{text}");
        assert_eq!(
            text.parse::<toml::Table>().unwrap(),
            MANIFEST.parse::<toml::Table>().unwrap()
        );
    }

    #[test]
    fn manifest_keeps_prose_at_l2() {
        let out = manifest(MANIFEST, Blindness::L2);
        let table: toml::Table = out.parse().unwrap();
        let package = table["package"].as_table().unwrap();
        assert_eq!(package["description"].as_str(), Some("Does things"));
        assert_eq!(package["readme"].as_str(), Some("README.md"));
    }

    #[test]
    fn prints_blank_lines_between_items() {
        let file = syn::parse_file(
            "#![no_std]\nuse a::b; use c::d; mod x; mod y; pub fn f() {} struct S; impl S { fn g() {} fn h() {} }",
        )
        .unwrap();
        assert_eq!(
            print(file),
            "#![no_std]\n\nuse a::b;\nuse c::d;\n\nmod x;\nmod y;\n\npub fn f() {}\n\nstruct S;\n\nimpl S {\n    fn g() {}\n    fn h() {}\n}\n"
        );
        assert_eq!(print(syn::parse_file("fn f() {}").unwrap()), "fn f() {}\n");
    }

    #[test]
    fn refuses_a_non_empty_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x"), "").unwrap();
        assert!(matches!(
            prepare_output(dir.path()),
            Err(ExtractError::OutputNotEmpty { .. })
        ));
        let empty = dir.path().join("new");
        prepare_output(&empty).unwrap();
        assert!(empty.is_dir());
    }
}
