//! Finding the configuration, the target and the runs.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use molde_core::config::{CONFIG_FILE_NAME, Config};
use molde_core::run::{RUNS_DIR, RunId, RunLayout, RunManifest};

/// `molde.toml` in the current directory, and the target crate it names.
pub fn load_config() -> anyhow::Result<(Config, PathBuf)> {
    let path = Path::new(CONFIG_FILE_NAME);
    if !path.is_file() {
        bail!("no {CONFIG_FILE_NAME} here (run `molde init` first)");
    }
    let config = Config::load(path)?;
    let root = std::env::current_dir()?.join(&config.target.path);
    let root = root
        .canonicalize()
        .with_context(|| format!("cannot find the target crate at {}", root.display()))?;
    Ok((config, root))
}

/// The package name in `<root>/Cargo.toml`.
pub fn crate_name(root: &Path) -> anyhow::Result<String> {
    let path = root.join("Cargo.toml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let manifest: toml::Table = text
        .parse()
        .with_context(|| format!("cannot parse {}", path.display()))?;
    manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .with_context(|| format!("{} has no package name", path.display()))
}

/// The commit `root` is at, if it is in a git repository.
pub fn git_commit(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The first line `program --version` prints.
pub fn version_of(program: &str) -> Option<String> {
    let output = Command::new(program).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    output
        .status
        .success()
        .then(|| text.lines().next().unwrap_or_default().trim().to_owned())
}

/// The run `id`, or the latest one, of the target in `root`.
pub fn open_run(root: &Path, id: Option<&str>) -> anyhow::Result<(RunLayout, RunManifest)> {
    let run_id: RunId = match id {
        Some(id) => id.parse()?,
        None => latest_run(root)?,
    };
    let layout = RunLayout::new(root, &run_id);
    let manifest = RunManifest::read(&layout.run_json())
        .with_context(|| format!("cannot open run {run_id}"))?;
    Ok((layout, manifest))
}

fn latest_run(root: &Path) -> anyhow::Result<RunId> {
    let dir = root.join(RUNS_DIR);
    let mut ids: Vec<RunId> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    ids.pop().context("no runs yet (run `molde extract` first)")
}
