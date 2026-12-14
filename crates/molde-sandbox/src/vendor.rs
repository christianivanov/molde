//! Offline dependencies: `cargo vendor` on the host, then a read-only Docker volume that every
//! sandbox of a run mounts (SPEC.md §5.2, ADR-003).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::SandboxError;
use crate::archive::pack_dir;
use crate::docker::{self, CLI_TIMEOUT, Docker, capture, run};
use crate::error::io_err;
use crate::image::{SandboxImage, VENDOR_DIR};

/// How long `cargo vendor` may take, downloads included.
const VENDOR_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A crate's dependencies, vendored on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendoredDeps {
    /// The directory `cargo vendor` filled.
    pub dir: PathBuf,
    /// The Cargo configuration a sandbox needs to build from them offline.
    pub cargo_config: String,
}

/// Runs `cargo vendor` for the crate in `crate_dir`, into `out`, which must not exist or be empty.
/// This runs on the host, outside any sandbox, and may download crates. It writes a
/// `Cargo.lock` into `crate_dir` when there is none, so call it before copying the crate anywhere.
pub fn vendor_dependencies(crate_dir: &Path, out: &Path) -> Result<VendoredDeps, SandboxError> {
    if out.exists() && fs::read_dir(out).map_err(io_err(out))?.next().is_some() {
        return Err(SandboxError::NotEmpty(out.to_owned()));
    }
    let mut command = Command::new("cargo");
    command
        .arg("vendor")
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .arg(out);
    let (done, stdout) = run(command, None, |o| capture(o, 1 << 20), VENDOR_TIMEOUT)?;
    done.success("cargo vendor")?;
    fs::create_dir_all(out).map_err(io_err(out))?;
    Ok(VendoredDeps {
        dir: out.to_owned(),
        cargo_config: sandbox_config(&stdout.text())?,
    })
}

/// Turns the configuration `cargo vendor` prints into one for the sandbox: every vendored
/// source points at the read-only mount, and Cargo stays offline.
fn sandbox_config(printed: &str) -> Result<String, SandboxError> {
    let mut config: toml::Table = printed
        .parse()
        .map_err(|e: toml::de::Error| SandboxError::VendorConfig(e.to_string()))?;
    if let Some(toml::Value::Table(sources)) = config.get_mut("source") {
        for (_, source) in sources.iter_mut() {
            if let toml::Value::Table(source) = source
                && source.contains_key("directory")
            {
                source.insert("directory".into(), VENDOR_DIR.into());
            }
        }
    }
    let mut net = toml::Table::new();
    net.insert("offline".into(), true.into());
    config.insert("net".into(), net.into());
    toml::to_string(&config).map_err(|e| SandboxError::VendorConfig(e.to_string()))
}

/// Vendored dependencies in a Docker volume, mounted read-only into sandboxes. The volume is
/// removed on drop.
#[derive(Debug)]
pub struct VendorVolume {
    docker: Docker,
    name: String,
    cargo_config: String,
}

impl VendorVolume {
    /// Copies `deps` into a new volume.
    pub fn create(
        docker: &Docker,
        image: &SandboxImage,
        deps: &VendoredDeps,
    ) -> Result<Self, SandboxError> {
        let name = docker.output(
            &["volume", "create", "--label", "molde.sandbox=1"],
            CLI_TIMEOUT,
        )?;
        let volume = Self {
            docker: docker.clone(),
            name,
            cargo_config: deps.cargo_config.clone(),
        };
        // A container that never starts, only to reach the volume with `docker cp`.
        let mount = format!("type=volume,src={},dst={VENDOR_DIR}", volume.name);
        let holder = docker.output(
            &[
                "create",
                "--label",
                "molde.sandbox=1",
                "--network",
                "none",
                "--mount",
                &mount,
                &image.tag,
                "true",
            ],
            CLI_TIMEOUT,
        )?;
        let feed = |w: &mut dyn std::io::Write| pack_dir(&deps.dir, &[], w);
        let copied = docker.feed(
            &["cp", "--archive", "-", &format!("{holder}:{VENDOR_DIR}")],
            &feed,
            VENDOR_COPY_TIMEOUT,
        );
        let removed = docker.output(&["rm", "--force", &holder], CLI_TIMEOUT);
        copied?;
        removed?;
        Ok(volume)
    }

    /// The volume's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The Cargo configuration that builds from this volume offline.
    pub fn cargo_config(&self) -> &str {
        &self.cargo_config
    }
}

const VENDOR_COPY_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl Drop for VendorVolume {
    fn drop(&mut self) {
        let args = ["volume", "rm", "--force", self.name.as_str()];
        let _ = docker::run(self.docker.command(&args), None, |_| (), CLI_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendored_sources_point_at_the_mount() {
        let printed = "\
[source.crates-io]
replace-with = \"vendored-sources\"

[source.\"git+https://example.com/x?rev=1\"]
git = \"https://example.com/x\"
rev = \"1\"
replace-with = \"vendored-sources\"

[source.vendored-sources]
directory = \"/Users/someone/run/vendor\"
";
        let config: toml::Table = sandbox_config(printed).unwrap().parse().unwrap();
        let sources = config["source"].as_table().unwrap();
        assert_eq!(
            sources["vendored-sources"]["directory"].as_str(),
            Some(VENDOR_DIR)
        );
        assert_eq!(
            sources["crates-io"]["replace-with"].as_str(),
            Some("vendored-sources")
        );
        assert_eq!(
            sources["git+https://example.com/x?rev=1"]["git"].as_str(),
            Some("https://example.com/x")
        );
        assert_eq!(config["net"]["offline"].as_bool(), Some(true));
    }

    #[test]
    fn a_crate_without_dependencies_still_builds_offline() {
        let config: toml::Table = sandbox_config("").unwrap().parse().unwrap();
        assert!(!config.contains_key("source"));
        assert_eq!(config["net"]["offline"].as_bool(), Some(true));
    }
}
