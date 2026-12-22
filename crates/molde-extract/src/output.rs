//! Writing the blank crate and the hidden tests to disk (SPEC §5.1.3–5).
//!
//! The blank crate holds:
//! - `Cargo.toml`, rewritten: no `[lints]`, no binaries, examples or benches, an empty
//!   `[workspace]` so it builds on its own wherever it is, and below L2 no crate-level prose
//!   (`description`, `readme`, `keywords`, ...);
//! - `Cargo.lock`, if the target has one;
//! - the library's modules, blanked and stripped, without the hidden unit tests;
//! - the non-Rust files next to them (data for `include_str!` and the like), except Markdown: it
//!   only ever feeds `#[doc = include_str!(...)]`, which the blank crate drops;
//! - `tests/`, with comments and docs stripped, without the hidden integration tests;
//! - `tests/molde_doctests.rs`: the visible doctests, as ordinary tests;
//! - the build script, if any, stripped the same way;
//! - at L2, the README.
//!
//! With obfuscation, all of it uses the new names (see [`crate::obfuscate`]): module and test files
//! move, the package and the library are called [`NEW_CRATE_NAME`], and the manifest loses the
//! crate's prose at every level, with its authors and metadata.
//!
//! The hidden tests go to `manifest.json` in their own directory, which never enters a sandbox.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use molde_core::config::{Blindness, Config, Obfuscate};

use crate::ExtractError;
use crate::blank::{FnChange, FnKey, plan};
use crate::doctest::{self, Doctest};
use crate::glob::FnFilter;
use crate::obfuscate::{
    FileMove, NEW_CRATE_NAME, RenameMap, module_files, plan_idents, rename_file, rename_source,
    test_files as renamed_test_files,
};
use crate::rewrite::{FileRole, rewrite_file};
use crate::select::{Target, select};
use crate::signature::{UserType, user_types};
use crate::source::CrateSource;
use crate::split::{
    FoundTest, HIDDEN_SCHEMA_VERSION, HiddenManifest, HiddenTest, TestCase, TestGroup, find_tests,
    split,
};

/// What to blank, how much the agent sees, and how to split the tests.
#[derive(Debug, Clone)]
pub struct BlankOptions {
    pub filter: FnFilter,
    pub blindness: Blindness,
    /// Share of each test group held back, in `[0, 1)`.
    pub hidden_ratio: f64,
    pub seed: u64,
    /// Rename the crate, its modules and its identifiers (SPEC §5.1.6).
    pub obfuscate: bool,
}

impl BlankOptions {
    /// The options a `molde.toml` asks for. `obfuscate = "auto"` is decided by whoever runs the
    /// extraction, which knows whether the crate is the user's own and what the memorization
    /// probe found (§8); here it counts as off.
    pub fn from_config(config: &Config) -> Result<Self, ExtractError> {
        Ok(Self {
            filter: FnFilter::from_config(&config.target)?,
            blindness: config.rebuild.blindness,
            hidden_ratio: config.rebuild.hidden_ratio,
            seed: config.rebuild.seed,
            obfuscate: config.rebuild.obfuscate == Obfuscate::On,
        })
    }
}

/// What [`blank_crate`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct BlankCrate {
    pub targets: Vec<Target>,
    /// The crate's types that the targets' signatures use.
    pub types: Vec<UserType>,
    /// Every function whose body was blanked or kept for a reason, or that was deleted.
    pub changes: Vec<FnChange>,
    /// By target path: the functions its original body uses whose bodies the agent can read.
    pub leaked_helpers: BTreeMap<String, Vec<String>>,
    /// Every test, visible or hidden.
    pub tests: Vec<TestCase>,
    /// Doctests that could not be turned into tests (their code does not parse once wrapped).
    /// They are in neither side of the split.
    pub unconverted_doctests: Vec<String>,
    /// With obfuscation, how names and files changed. Targets, changes and test ids use the
    /// original names.
    pub renames: Option<RenameMap>,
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

/// The version of an obfuscated package: the real one would help recognize the crate.
const NEW_VERSION: &str = "0.0.0";

/// The name of the manifest of hidden tests.
pub const HIDDEN_MANIFEST: &str = "manifest.json";

/// A library file, parsed, with what it is.
struct LibFile {
    role: FileRole,
    /// The path of the module at its top, such as `crate::parse`.
    module: String,
    /// The `#[cfg]` predicates of that module.
    cfg: Vec<String>,
    ast: syn::File,
}

/// Builds the blank crate of the target in `root` into `blank`, and its hidden tests into
/// `hidden`. Neither directory may exist with something in it.
pub fn blank_crate(
    root: &Path,
    blank: &Path,
    hidden: &Path,
    options: &BlankOptions,
) -> Result<BlankCrate, ExtractError> {
    let source = CrateSource::load(root)?;
    let targets = select(&source, &options.filter);
    prepare_output(blank)?;
    prepare_output(hidden)?;
    let level = options.blindness;

    // Library files, each with the role of the first module it holds.
    let mut lib_files: BTreeMap<PathBuf, LibFile> = BTreeMap::new();
    for (i, module) in source.modules().iter().enumerate() {
        if lib_files.contains_key(&module.file) {
            continue;
        }
        let ast = parse(root, &module.file)?;
        lib_files.insert(
            module.file.clone(),
            LibFile {
                role: FileRole {
                    lib_root: i == 0,
                    public: module.is_pub,
                    test: module.cfg_test,
                },
                module: module.path_string(),
                cfg: module.cfg.clone(),
                ast,
            },
        );
    }
    let test_files: Vec<(PathBuf, syn::File)> = rust_files(root, Path::new("tests"))?
        .into_iter()
        .map(|path| parse(root, &path).map(|ast| (path, ast)))
        .collect::<Result<_, _>>()?;

    // Every test, then the split.
    let mut found: Vec<(TestGroup, PathBuf, FoundTest)> = Vec::new();
    let mut doctests: Vec<Doctest> = Vec::new();
    for (path, file) in &lib_files {
        for test in find_tests(&file.ast, path, &file.module) {
            found.push((TestGroup::Unit, path.clone(), test));
        }
        if !file.role.test {
            doctest::collect(&file.ast, &file.module, &file.cfg, &mut doctests);
        }
    }
    for (path, ast) in &test_files {
        for test in find_tests(ast, path, &path.display().to_string()) {
            found.push((TestGroup::Integration, path.clone(), test));
        }
    }
    let doctest_file = doctest_file_name(root);
    let (converted, unconverted_doctests) = convert(&doctests);
    // Every converted doctest parses on its own, so they parse together.
    let doctest_ast = syn::parse_file(
        &converted
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap_or_else(|_| syn::parse_quote!());
    let outside_tests: Vec<&syn::File> = test_files
        .iter()
        .map(|(_, ast)| ast)
        .chain(std::iter::once(&doctest_ast))
        .collect();
    let plan = plan(&source, &targets, &outside_tests);
    let mut tests: Vec<TestCase> = found
        .iter()
        .map(|(group, _, t)| TestCase {
            id: t.id.clone(),
            group: *group,
            hidden: false,
        })
        .chain(converted.iter().map(|(id, _)| TestCase {
            id: id.clone(),
            group: TestGroup::Doctest,
            hidden: false,
        }))
        .collect();
    split(&mut tests, options.hidden_ratio, options.seed);
    let hidden_ids: BTreeSet<(TestGroup, &str)> = tests
        .iter()
        .filter(|t| t.hidden)
        .map(|t| (t.group, t.id.as_str()))
        .collect();
    let is_hidden = |group: TestGroup, id: &str| hidden_ids.contains(&(group, id));
    let removed: BTreeSet<FnKey> = found
        .iter()
        .filter(|(group, _, t)| is_hidden(*group, &t.id))
        .map(|(_, _, t)| t.key.clone())
        .collect();
    let manifest_path = PathBuf::from("Cargo.toml");
    let mut manifest = read_manifest(root, &manifest_path)?;
    let renames = options.obfuscate.then(|| {
        let crate_name = lib_name(&manifest).unwrap_or_default();
        let files: Vec<&syn::File> = lib_files
            .values()
            .map(|f| &f.ast)
            .chain(outside_tests.iter().copied())
            .collect();
        let idents = plan_idents(&crate_name, &dependency_names(&manifest), &files);
        let test_paths: Vec<PathBuf> = test_files.iter().map(|(p, _)| p.clone()).collect();
        let mut files = module_files(&source, &idents);
        files.extend(renamed_test_files(&test_paths, &idents));
        RenameMap {
            crate_name,
            new_crate_name: NEW_CRATE_NAME.to_owned(),
            idents,
            files,
        }
    });
    // Renames a rewritten file, which then goes to its new place.
    let rename = |ast: &mut syn::File, path: &Path| -> Result<PathBuf, ExtractError> {
        let Some(map) = &renames else {
            return Ok(path.to_path_buf());
        };
        let to = map.file(path);
        rename_file(
            ast,
            map,
            &FileMove {
                from: path,
                to: &to,
            },
        )
        .map_err(|source| ExtractError::Parse {
            path: to.clone(),
            line: source.span().start().line,
            column: source.span().start().column + 1,
            source,
        })?;
        Ok(to)
    };

    // The library.
    for (path, file) in lib_files {
        let mut ast = file.ast;
        rewrite_file(&mut ast, &path, file.role, Some(&plan), &removed, level);
        let to = rename(&mut ast, &path)?;
        write(blank, &to, &print(ast))?;
    }
    let lib_dir = source
        .modules()
        .first()
        .and_then(|m| m.file.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    if !lib_dir.as_os_str().is_empty() {
        let module_files: BTreeSet<&PathBuf> = source.modules().iter().map(|m| &m.file).collect();
        for path in walk(root, &lib_dir)? {
            let rust_or_docs = path.extension().is_some_and(|e| e == "rs" || e == "md");
            if !rust_or_docs && !module_files.contains(&path) {
                copy(root, blank, &path)?;
            }
        }
    }

    // Integration tests, the visible doctests, and the rest of `tests/`.
    let test_role = FileRole {
        lib_root: false,
        public: false,
        test: true,
    };
    for (path, mut ast) in test_files {
        rewrite_file(&mut ast, &path, test_role, None, &removed, level);
        let to = rename(&mut ast, &path)?;
        write(blank, &to, &print(ast))?;
    }
    let tests_dir = Path::new("tests");
    if root.join(tests_dir).is_dir() {
        for path in walk(root, tests_dir)? {
            if path.extension().is_none_or(|e| e != "rs") {
                copy(root, blank, &path)?;
            }
        }
    }
    let visible_doctests: Vec<&str> = converted
        .iter()
        .filter(|(id, _)| !is_hidden(TestGroup::Doctest, id))
        .map(|(_, text)| text.as_str())
        .collect();
    if !visible_doctests.is_empty() {
        let text = doctest_prelude(&manifest) + &visible_doctests.join("\n");
        let mut ast = syn::parse_file(&text).map_err(|source| ExtractError::Parse {
            path: doctest_file.clone(),
            line: source.span().start().line,
            column: source.span().start().column + 1,
            source,
        })?;
        rename(&mut ast, &doctest_file)?;
        write(blank, &doctest_file, &print(ast))?;
    }

    // The manifest, the build script, the README and the lockfile.
    if let Some(build) = build_script(root, &manifest) {
        let mut file = parse(root, &build)?;
        let none = BTreeSet::new();
        rewrite_file(&mut file, &build, test_role, None, &none, Blindness::L0);
        write(blank, &build, &print(file))?;
    }
    if level == Blindness::L2
        && let Some(readme) = readme(root, &manifest)
    {
        match &renames {
            Some(map) => write(blank, &readme, &map.text(&read_text(root, &readme)?))?,
            None => copy(root, blank, &readme)?,
        }
    }
    let package_name = package(&manifest)
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let doctest_target = (!visible_doctests.is_empty()).then_some(doctest_file.as_path());
    if let Some(map) = &renames {
        obfuscate_manifest(&mut manifest, map);
    }
    rewrite_manifest(&mut manifest, level, doctest_target);
    write(
        blank,
        &manifest_path,
        &manifest_text(manifest, &manifest_path)?,
    )?;
    let lock = PathBuf::from("Cargo.lock");
    if root.join(&lock).is_file() {
        match (&renames, &package_name) {
            (Some(_), Some(name)) => {
                let text = rename_lock_package(&read_text(root, &lock)?, name);
                write(blank, &lock, &text)?;
            }
            _ => copy(root, blank, &lock)?,
        }
    }

    // The hidden tests.
    let mut hidden_tests: Vec<HiddenTest> = found
        .into_iter()
        .filter(|(group, _, t)| is_hidden(*group, &t.id))
        .map(|(group, file, t)| HiddenTest {
            id: t.id,
            group,
            file,
            module: t.module,
            source: t.source,
        })
        .collect();
    let doctest_file_for_hidden = doctest_file.clone();
    hidden_tests.extend(
        converted
            .iter()
            .filter(|(id, _)| is_hidden(TestGroup::Doctest, id))
            .map(|(id, text)| HiddenTest {
                id: id.clone(),
                group: TestGroup::Doctest,
                file: doctest_file.clone(),
                module: Vec::new(),
                source: text.clone(),
            }),
    );
    if let Some(map) = &renames {
        for test in &mut hidden_tests {
            let to = if test.group == TestGroup::Doctest {
                doctest_file_for_hidden.clone()
            } else {
                map.file(&test.file)
            };
            test.source = rename_source(
                &test.source,
                map,
                &FileMove {
                    from: &test.file,
                    to: &to,
                },
            );
            test.file = to;
            for segment in &mut test.module {
                *segment = map.ident(segment).to_owned();
            }
        }
    }
    let manifest = HiddenManifest {
        schema_version: HIDDEN_SCHEMA_VERSION,
        seed: options.seed,
        hidden_ratio: options.hidden_ratio,
        obfuscated: renames.is_some(),
        tests: hidden_tests,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| ExtractError::Manifest {
        path: PathBuf::from(HIDDEN_MANIFEST),
        message: e.to_string(),
    })?;
    write(hidden, Path::new(HIDDEN_MANIFEST), &(json + "\n"))?;

    let types = user_types(&source, &targets);
    let leaked_helpers = targets
        .iter()
        .filter_map(|t| {
            let paths = plan.leaked.get(&(t.file.clone(), t.line, t.column))?;
            Some((t.path.clone(), paths.clone()))
        })
        .collect();
    Ok(BlankCrate {
        targets,
        types,
        changes: plan.changes,
        leaked_helpers,
        tests,
        unconverted_doctests,
        renames,
    })
}

/// Doctests as test functions: `(id, text)` for those that convert, and the ids of the rest.
fn convert(doctests: &[Doctest]) -> (Vec<(String, String)>, Vec<String>) {
    let mut names = BTreeSet::new();
    let mut converted = Vec::new();
    let mut unconverted = Vec::new();
    for d in doctests {
        let name = unique_name(&d.id, &mut names);
        match doctest::as_test(d, &name) {
            Some(text) => converted.push((d.id.clone(), text)),
            None => unconverted.push(d.id.clone()),
        }
    }
    (converted, unconverted)
}

/// All the doctests of the crate in `root` as one test file, with nothing hidden or blanked, and
/// the ids of those that do not convert. For checking the conversion against the original crate.
pub fn doctests_as_tests(root: &Path) -> Result<(String, Vec<String>), ExtractError> {
    let source = CrateSource::load(root)?;
    let mut doctests = Vec::new();
    let mut seen = BTreeSet::new();
    for module in source.modules() {
        if module.cfg_test || !seen.insert(module.file.clone()) {
            continue;
        }
        let ast = parse(root, &module.file)?;
        doctest::collect(&ast, &module.path_string(), &module.cfg, &mut doctests);
    }
    let (converted, unconverted) = convert(&doctests);
    let manifest = read_manifest(root, Path::new("Cargo.toml"))?;
    let texts: Vec<String> = std::iter::once(doctest_prelude(&manifest))
        .chain(converted.into_iter().map(|(_, text)| text))
        .collect();
    Ok((texts.join("\n"), unconverted))
}

/// `tests/molde_doctests.rs`, or with a number if the target already has that file.
fn doctest_file_name(root: &Path) -> PathBuf {
    (1..)
        .map(|n| match n {
            1 => PathBuf::from("tests/molde_doctests.rs"),
            n => PathBuf::from(format!("tests/molde_doctests_{n}.rs")),
        })
        .find(|p| !root.join(p).exists())
        .unwrap_or_else(|| PathBuf::from("tests/molde_doctests.rs"))
}

/// A test function name for a doctest id: `crate::m::f#0` becomes `doctest_m_f_0`.
fn unique_name(id: &str, taken: &mut BTreeSet<String>) -> String {
    let id = id.strip_prefix("crate").unwrap_or(id);
    let mut base = String::from("doctest");
    for word in id.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !word.is_empty() {
            base.push('_');
            base.push_str(&word.to_ascii_lowercase());
        }
    }
    let mut name = base.clone();
    let mut n = 2;
    while !taken.insert(name.clone()) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

/// The `.rs` files under `dir` (relative to `root`), if it exists.
pub(crate) fn rust_files(root: &Path, dir: &Path) -> Result<Vec<PathBuf>, ExtractError> {
    if !root.join(dir).is_dir() {
        return Ok(Vec::new());
    }
    Ok(walk(root, dir)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .collect())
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

pub(crate) fn parse(root: &Path, path: &Path) -> Result<syn::File, ExtractError> {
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

/// A copy of the target crate as it is, for the differential harness (SPEC.md §5.4): `src/`, the
/// build script and the lockfile, with the manifest rewritten as for the blank crate so that it
/// builds on its own anywhere, but nothing else changed. `out` must not exist or be empty.
pub fn original_crate(root: &Path, out: &Path) -> Result<(), ExtractError> {
    prepare_output(out)?;
    let manifest_path = PathBuf::from("Cargo.toml");
    let mut manifest = read_manifest(root, &manifest_path)?;
    for file in walk(root, Path::new("src"))? {
        copy(root, out, &file)?;
    }
    if let Some(build) = build_script(root, &manifest) {
        copy(root, out, &build)?;
    }
    let lock = PathBuf::from("Cargo.lock");
    if root.join(&lock).is_file() {
        copy(root, out, &lock)?;
    }
    rewrite_manifest(&mut manifest, Blindness::L2, None);
    write(
        out,
        &manifest_path,
        &manifest_text(manifest, &manifest_path)?,
    )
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

/// The library's name in Rust paths: `[lib] name`, or the package name with `-` as `_`.
fn lib_name(manifest: &toml::Table) -> Option<String> {
    manifest
        .get("lib")
        .and_then(|lib| lib.get("name"))
        .and_then(toml::Value::as_str)
        .or_else(|| package(manifest)?.get("name")?.as_str())
        .map(|n| n.replace('-', "_"))
}

/// The names the dependencies are known by in code, from every dependency table.
fn dependency_names(manifest: &toml::Table) -> BTreeSet<String> {
    let tables = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut names = BTreeSet::new();
    let mut add = |table: &toml::Table| {
        for key in tables {
            if let Some(toml::Value::Table(deps)) = table.get(key) {
                for (name, spec) in deps {
                    names.insert(name.replace('-', "_"));
                    if let Some(package) = spec.get("package").and_then(toml::Value::as_str) {
                        names.insert(package.replace('-', "_"));
                    }
                }
            }
        }
    };
    add(manifest);
    if let Some(toml::Value::Table(targets)) = manifest.get("target") {
        for target in targets.values() {
            if let toml::Value::Table(target) = target {
                add(target);
            }
        }
    }
    names
}

/// The manifest of an obfuscated crate: the new name for the package and the library, the new
/// paths of the library root and the test targets, and nothing that describes the crate.
fn obfuscate_manifest(manifest: &mut toml::Table, map: &RenameMap) {
    if let Some(toml::Value::Table(package)) = manifest.get_mut("package") {
        package.insert(
            "name".to_owned(),
            toml::Value::String(map.new_crate_name.clone()),
        );
        package.insert(
            "version".to_owned(),
            toml::Value::String(NEW_VERSION.to_owned()),
        );
        for key in
            PROSE_KEYS
                .iter()
                .chain(&["authors", "metadata", "include", "exclude", "default-run"])
        {
            package.remove(*key);
        }
    }
    if let Some(toml::Value::Table(lib)) = manifest.get_mut("lib") {
        if lib.contains_key("name") {
            lib.insert(
                "name".to_owned(),
                toml::Value::String(map.new_crate_name.clone()),
            );
        }
        if let Some(toml::Value::String(path)) = lib.get_mut("path") {
            *path = map
                .file(Path::new(path))
                .to_string_lossy()
                .replace('\\', "/");
        }
    }
    if let Some(toml::Value::Array(targets)) = manifest.get_mut("test") {
        for target in targets {
            let toml::Value::Table(target) = target else {
                continue;
            };
            let name = target.get("name").and_then(toml::Value::as_str);
            let path = match (target.get("path").and_then(toml::Value::as_str), name) {
                (Some(path), _) => PathBuf::from(path),
                (None, Some(name)) => {
                    let file = PathBuf::from(format!("tests/{name}.rs"));
                    if map.files.contains_key(&file) {
                        file
                    } else {
                        PathBuf::from(format!("tests/{name}/main.rs"))
                    }
                }
                (None, None) => continue,
            };
            let Some(new) = map.files.get(&path) else {
                continue;
            };
            let new_name = if new.file_name().is_some_and(|f| f == "main.rs") {
                new.parent().and_then(Path::file_name)
            } else {
                new.file_stem()
            };
            if let Some(new_name) = new_name {
                target.insert(
                    "name".to_owned(),
                    toml::Value::String(new_name.to_string_lossy().into_owned()),
                );
            }
            target.insert(
                "path".to_owned(),
                toml::Value::String(new.to_string_lossy().replace('\\', "/")),
            );
        }
    }
}

/// `Cargo.lock` with the root package (named `name`, with no `source`) renamed and its version
/// reset. The text is edited, not reprinted, so the lockfile keeps Cargo's layout.
fn rename_lock_package(text: &str, name: &str) -> String {
    let old = format!("name = \"{name}\"\n");
    let new = format!("name = \"{NEW_CRATE_NAME}\"\n");
    text.split_inclusive("[[package]]")
        .map(|block| {
            if !block.contains(&old) || block.contains("\nsource = ") {
                return block.to_owned();
            }
            block
                .split_inclusive('\n')
                .map(|line| {
                    if line == old {
                        new.clone()
                    } else if line.starts_with("version = ") {
                        format!("version = \"{NEW_VERSION}\"\n")
                    } else {
                        line.to_owned()
                    }
                })
                .collect()
        })
        .collect()
}

fn read_text(root: &Path, path: &Path) -> Result<String, ExtractError> {
    let full = root.join(path);
    fs::read_to_string(&full).map_err(|source| ExtractError::Io { path: full, source })
}

/// What the converted doctests need at the top of their file. In edition 2015 the library is only
/// in scope through `extern crate`, which rustdoc adds to each doctest.
fn doctest_prelude(manifest: &toml::Table) -> String {
    let edition = package(manifest).and_then(|p| p.get("edition"));
    let is_2015 = match edition {
        None => true,
        Some(value) => value.as_str() == Some("2015"),
    };
    if !is_2015 {
        return String::new();
    }
    lib_name(manifest)
        .map(|n| format!("extern crate {n};\n"))
        .unwrap_or_default()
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

/// Keeps what builds the library and its tests. `doctests` is the converted
/// doctest file, registered as a test target when the package turns off test
/// discovery.
fn rewrite_manifest(manifest: &mut toml::Table, level: Blindness, doctests: Option<&Path>) {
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
    let discovers_tests = manifest
        .get("package")
        .and_then(|p| p.get("autotests"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);
    if let Some(path) = doctests
        && !discovers_tests
    {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        let mut target = toml::Table::new();
        target.insert(
            "name".to_owned(),
            toml::Value::String(name.unwrap_or_default()),
        );
        target.insert(
            "path".to_owned(),
            toml::Value::String(path.to_string_lossy().replace('\\', "/")),
        );
        let targets = manifest
            .entry("test")
            .or_insert_with(|| toml::Value::Array(Vec::new()));
        if let toml::Value::Array(targets) = targets {
            targets.push(toml::Value::Table(target));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(text: &str, level: Blindness) -> String {
        let mut manifest: toml::Table = text.parse().unwrap();
        rewrite_manifest(&mut manifest, level, None);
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
    fn the_doctest_file_is_registered_only_when_discovery_is_off() {
        let file = Path::new("tests/molde_doctests.rs");
        let mut on: toml::Table = MANIFEST.parse().unwrap();
        rewrite_manifest(&mut on, Blindness::L0, Some(file));
        assert_eq!(on["test"].as_array().unwrap().len(), 1);

        let off = MANIFEST.replace("[package]", "[package]\nautotests = false");
        let mut off: toml::Table = off.parse().unwrap();
        rewrite_manifest(&mut off, Blindness::L0, Some(file));
        let targets = off["test"].as_array().unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[1]["name"].as_str(), Some("molde_doctests"));
        assert_eq!(targets[1]["path"].as_str(), Some("tests/molde_doctests.rs"));
    }

    #[test]
    fn edition_2015_doctests_import_the_library() {
        let prelude = |text: &str| doctest_prelude(&text.parse().unwrap());
        assert_eq!(
            prelude("[package]\nname = \"str-sim\""),
            "extern crate str_sim;\n"
        );
        assert_eq!(
            prelude("[package]\nname = \"a\"\nedition = \"2015\"\n[lib]\nname = \"b\""),
            "extern crate b;\n"
        );
        assert_eq!(prelude("[package]\nname = \"a\"\nedition = \"2018\""), "");
    }

    #[test]
    fn the_lockfile_renames_the_root_package_only() {
        let lock = "version = 4\n\n[[package]]\nname = \"demo\"\nversion = \"1.2.3\"\ndependencies = [\n \"dep\",\n]\n\n[[package]]\nname = \"demo\"\nversion = \"0.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        let out = rename_lock_package(lock, "demo");
        assert!(
            out.contains("name = \"target_crate\"\nversion = \"0.0.0\"\ndependencies"),
            "{out}"
        );
        assert!(
            out.contains("name = \"demo\"\nversion = \"0.9.0\"\nsource"),
            "{out}"
        );
        assert!(out.starts_with("version = 4\n"), "{out}");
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

    #[test]
    fn the_original_is_copied_unchanged_but_builds_alone() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        fs::create_dir_all(r.join("src/inner")).unwrap();
        fs::create_dir_all(r.join("tests")).unwrap();
        fs::write(
            r.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints.rust]\nunsafe_code = \"deny\"\n",
        )
        .unwrap();
        let lib = "// planted\npub fn f() -> u8 { 1 }\n#[cfg(test)]\nmod tests {}\n";
        fs::write(r.join("src/lib.rs"), lib).unwrap();
        fs::write(r.join("src/inner/data.txt"), "data").unwrap();
        fs::write(r.join("tests/it.rs"), "").unwrap();
        let out = tempfile::tempdir().unwrap();
        original_crate(r, out.path()).unwrap();
        assert_eq!(
            fs::read_to_string(out.path().join("src/lib.rs")).unwrap(),
            lib
        );
        assert!(out.path().join("src/inner/data.txt").is_file());
        assert!(!out.path().join("tests").exists());
        let manifest = fs::read_to_string(out.path().join("Cargo.toml")).unwrap();
        assert!(manifest.contains("[workspace]"), "{manifest}");
        assert!(!manifest.contains("lints"), "{manifest}");
        assert!(matches!(
            original_crate(r, out.path()),
            Err(ExtractError::OutputNotEmpty { .. })
        ));
    }
}
