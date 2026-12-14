//! Loading a target crate: the library root and every module file it declares.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use syn::{Expr, ExprLit, Item, Lit, Meta};

use crate::ExtractError;
use crate::attrs::{cfg_predicates, is_cfg_test};

/// The library root used when `Cargo.toml` has no `[lib] path`.
const DEFAULT_LIB_ROOT: &str = "src/lib.rs";

/// A target crate, parsed: one entry per module, inline modules included.
pub struct CrateSource {
    modules: Vec<ModuleSource>,
}

/// One module of the target crate.
pub struct ModuleSource {
    /// Path segments, starting with `crate`.
    pub path: Vec<String>,
    /// The file that holds the module's items, relative to the crate root.
    pub file: PathBuf,
    /// Whether the module is declared `pub`. The crate root counts as public.
    pub is_pub: bool,
    /// Whether the module only exists in test builds (`#[cfg(test)]`, here or in an ancestor).
    pub cfg_test: bool,
    /// The `#[cfg(...)]` predicates on the module's declaration and its ancestors', as token
    /// text, outermost first. The module exists when they all hold.
    pub cfg: Vec<String>,
    /// Index of the parent module in [`CrateSource::modules`]; `None` for the crate root.
    pub parent: Option<usize>,
    /// The module's own items. Submodules appear here as `mod` items, and also as modules of
    /// their own.
    pub items: Vec<Item>,
}

impl ModuleSource {
    /// The module path, such as `crate::parse::number`.
    pub fn path_string(&self) -> String {
        self.path.join("::")
    }
}

impl CrateSource {
    /// Loads the crate whose `Cargo.toml` is in `root`.
    pub fn load(root: &Path) -> Result<Self, ExtractError> {
        Self::load_with(&Disk { root })
    }

    /// Builds a crate from in-memory files, keyed by their path relative to the crate root, such
    /// as `src/lib.rs`. A `Cargo.toml` entry is optional.
    pub fn from_files<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, ExtractError> {
        let files = files
            .into_iter()
            .map(|(path, text)| (PathBuf::from(path), text.to_owned()))
            .collect();
        Self::load_with(&Memory { files })
    }

    /// All modules, the crate root first, then in declaration order (depth first).
    pub fn modules(&self) -> &[ModuleSource] {
        &self.modules
    }

    fn load_with(files: &dyn Files) -> Result<Self, ExtractError> {
        let lib_root = lib_root(files)?;
        let items = parse_file(files, &lib_root)?;
        let child_dir = parent_dir(&lib_root);
        let mut loader = Loader {
            files,
            modules: Vec::new(),
        };
        loader.add_module(Module {
            path: vec!["crate".to_owned()],
            file: lib_root,
            child_dir,
            inline: false,
            is_pub: true,
            cfg_test: false,
            cfg: Vec::new(),
            parent: None,
            items,
        })?;
        Ok(Self {
            modules: loader.modules,
        })
    }
}

/// Where module files come from: the disk, or memory in tests.
trait Files {
    fn read(&self, path: &Path) -> Result<Option<String>, ExtractError>;
}

struct Disk<'a> {
    root: &'a Path,
}

impl Files for Disk<'_> {
    fn read(&self, path: &Path) -> Result<Option<String>, ExtractError> {
        let full = self.root.join(path);
        match fs::read_to_string(&full) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(ExtractError::Io { path: full, source }),
        }
    }
}

struct Memory {
    files: BTreeMap<PathBuf, String>,
}

impl Files for Memory {
    fn read(&self, path: &Path) -> Result<Option<String>, ExtractError> {
        Ok(self.files.get(path).cloned())
    }
}

/// The library root from `Cargo.toml` (`[lib] path`), or `src/lib.rs`.
fn lib_root(files: &dyn Files) -> Result<PathBuf, ExtractError> {
    let manifest_path = PathBuf::from("Cargo.toml");
    let Some(text) = files.read(&manifest_path)? else {
        return Ok(PathBuf::from(DEFAULT_LIB_ROOT));
    };
    let manifest: toml::Table =
        text.parse()
            .map_err(|e: toml::de::Error| ExtractError::Manifest {
                path: manifest_path.clone(),
                message: e.to_string(),
            })?;
    let path = manifest
        .get("lib")
        .and_then(|lib| lib.get("path"))
        .map(|path| {
            path.as_str().ok_or_else(|| ExtractError::Manifest {
                path: manifest_path.clone(),
                message: "`lib.path` must be a string".to_owned(),
            })
        })
        .transpose()?;
    Ok(PathBuf::from(path.unwrap_or(DEFAULT_LIB_ROOT)))
}

fn parse_file(files: &dyn Files, path: &Path) -> Result<Vec<Item>, ExtractError> {
    let text = files.read(path)?.ok_or_else(|| ExtractError::MissingFile {
        path: path.to_owned(),
    })?;
    let file = syn::parse_file(&text).map_err(|source| {
        let start = source.span().start();
        ExtractError::Parse {
            path: path.to_owned(),
            line: start.line,
            column: start.column + 1,
            source,
        }
    })?;
    Ok(file.items)
}

fn parent_dir(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// A module being loaded.
struct Module {
    path: Vec<String>,
    file: PathBuf,
    /// Where the files of its `mod name;` children are looked up.
    child_dir: PathBuf,
    /// Declared as `mod name { ... }` rather than in a file of its own.
    inline: bool,
    is_pub: bool,
    cfg_test: bool,
    cfg: Vec<String>,
    parent: Option<usize>,
    items: Vec<Item>,
}

struct Loader<'a> {
    files: &'a dyn Files,
    modules: Vec<ModuleSource>,
}

impl Loader<'_> {
    fn add_module(&mut self, mut module: Module) -> Result<(), ExtractError> {
        let index = self.modules.len();
        let items = std::mem::take(&mut module.items);
        let children: Vec<syn::ItemMod> = items
            .iter()
            .filter_map(|item| match item {
                Item::Mod(m) => Some(m.clone()),
                _ => None,
            })
            .collect();
        self.modules.push(ModuleSource {
            path: module.path.clone(),
            file: module.file.clone(),
            is_pub: module.is_pub,
            cfg_test: module.cfg_test,
            cfg: module.cfg.clone(),
            parent: module.parent,
            items,
        });
        for child in children {
            let name = child.ident.to_string();
            let mut path = module.path.clone();
            path.push(name.clone());
            let is_pub = matches!(child.vis, syn::Visibility::Public(_));
            let cfg_test = module.cfg_test || is_cfg_test(&child.attrs);
            let mut cfg = module.cfg.clone();
            cfg.extend(cfg_predicates(&child.attrs));
            let inline = child.content.is_some();
            let (file, child_dir, items) = match child.content {
                // An inline module: its items are here, its file children are one level down.
                Some((_, items)) => (module.file.clone(), module.child_dir.join(&name), items),
                None => {
                    let file = self.module_file(&module, &child, &path)?;
                    let child_dir = if path_attr(&child.attrs).is_some()
                        || file.file_name().is_some_and(|f| f == "mod.rs")
                    {
                        parent_dir(&file)
                    } else {
                        module.child_dir.join(&name)
                    };
                    let items = parse_file(self.files, &file)?;
                    (file, child_dir, items)
                }
            };
            self.add_module(Module {
                path,
                file,
                child_dir,
                inline,
                is_pub,
                cfg_test,
                cfg,
                parent: Some(index),
                items,
            })?;
        }
        Ok(())
    }

    /// The file of `mod name;`: `#[path]` if present, otherwise `name.rs` or `name/mod.rs`.
    fn module_file(
        &self,
        parent: &Module,
        child: &syn::ItemMod,
        path: &[String],
    ) -> Result<PathBuf, ExtractError> {
        if let Some(explicit) = path_attr(&child.attrs) {
            // Relative to the directory of the declaring file (or, inside an inline module, to
            // that module's directory).
            let base = if parent.inline {
                parent.child_dir.clone()
            } else {
                parent_dir(&parent.file)
            };
            return Ok(base.join(explicit));
        }
        let name = child.ident.to_string();
        let candidates = [
            parent.child_dir.join(format!("{name}.rs")),
            parent.child_dir.join(&name).join("mod.rs"),
        ];
        for candidate in &candidates {
            if self.files.read(candidate)?.is_some() {
                return Ok(candidate.clone());
            }
        }
        Err(ExtractError::MissingModule {
            module: path.join("::"),
            declared_in: parent.file.clone(),
            candidates: candidates.to_vec(),
        })
    }
}

/// The value of `#[path = "..."]`, if any.
fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        Meta::NameValue(nv) if nv.path.is_ident("path") => match &nv.value {
            Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            }) => Some(s.value()),
            _ => None,
        },
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(source: &CrateSource) -> Vec<(String, String)> {
        source
            .modules()
            .iter()
            .map(|m| (m.path_string(), m.file.display().to_string()))
            .collect()
    }

    #[test]
    fn follows_file_and_inline_modules() {
        let source = CrateSource::from_files([
            ("src/lib.rs", "pub mod a; mod b; pub mod c { pub mod d; }"),
            ("src/a.rs", "pub mod nested;"),
            ("src/a/nested.rs", ""),
            ("src/b/mod.rs", "mod inner;"),
            ("src/b/inner.rs", ""),
            ("src/c/d.rs", ""),
        ])
        .unwrap();
        assert_eq!(
            paths(&source),
            [
                ("crate", "src/lib.rs"),
                ("crate::a", "src/a.rs"),
                ("crate::a::nested", "src/a/nested.rs"),
                ("crate::b", "src/b/mod.rs"),
                ("crate::b::inner", "src/b/inner.rs"),
                ("crate::c", "src/lib.rs"),
                ("crate::c::d", "src/c/d.rs"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        let visibility: Vec<bool> = source.modules().iter().map(|m| m.is_pub).collect();
        assert_eq!(visibility, [true, true, true, false, false, true, true]);
    }

    #[test]
    fn honours_path_attributes_and_the_manifest() {
        let source = CrateSource::from_files([
            (
                "Cargo.toml",
                "[package]\nname = \"x\"\n[lib]\npath = \"lib/root.rs\"\n",
            ),
            ("lib/root.rs", "#[path = \"other/place.rs\"] pub mod moved;"),
            ("lib/other/place.rs", "pub mod child;"),
            ("lib/other/child.rs", ""),
        ])
        .unwrap();
        assert_eq!(
            paths(&source),
            [
                ("crate", "lib/root.rs"),
                ("crate::moved", "lib/other/place.rs"),
                ("crate::moved::child", "lib/other/child.rs"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
    }

    #[test]
    fn marks_test_only_modules() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub mod a { #[cfg(test)] mod tests { mod deeper {} } }",
        )])
        .unwrap();
        let cfg_test: Vec<bool> = source.modules().iter().map(|m| m.cfg_test).collect();
        assert_eq!(cfg_test, [false, false, true, true]);
    }

    #[test]
    fn a_missing_module_file_is_an_error() {
        let Err(err) = CrateSource::from_files([("src/lib.rs", "mod gone;")]) else {
            panic!("expected an error");
        };
        assert!(
            matches!(err, ExtractError::MissingModule { ref module, .. } if module == "crate::gone")
        );
        assert!(err.to_string().contains("src/gone.rs"), "{err}");
    }

    #[test]
    fn a_syntax_error_reports_its_position() {
        let Err(err) = CrateSource::from_files([("src/lib.rs", "pub fn f() {}\nfn (")]) else {
            panic!("expected an error");
        };
        assert!(err.to_string().starts_with("src/lib.rs:2:"), "{err}");
    }
}
