//! The sandbox image: the official Rust image at the host's version, plus an unprivileged user
//! (ADR-003, "Toolchain: from the image, not the host").

use std::process::Command;
use std::time::Duration;

use crate::SandboxError;
use crate::docker::Docker;

/// The unprivileged user every sandbox command runs as.
pub const SANDBOX_USER: &str = "1000:1000";
/// The workspace: a fresh copy of the blank crate, the only place an agent's work persists.
pub const WORKSPACE: &str = "/work";
/// Build output, kept apart from the workspace so exporting it never copies `target/`.
pub const TARGET_DIR: &str = "/target";
/// Vendored dependencies, read-only.
pub const VENDOR_DIR: &str = "/vendor";
/// `CARGO_HOME`, where molde writes the offline Cargo configuration.
pub const CARGO_HOME: &str = "/home/molde/.cargo";

/// How long building the image may take, including pulling its base.
const BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The image's Dockerfile, with `{base}` for the base image.
const DOCKERFILE: &str = "\
FROM {base}
RUN useradd --create-home --uid 1000 --user-group molde \\
 && mkdir -p /work /target /vendor /home/molde/.cargo \\
 && chown molde:molde /work /target /vendor /home/molde/.cargo
USER 1000:1000
ENV CARGO_HOME=/home/molde/.cargo CARGO_TARGET_DIR=/target CARGO_NET_OFFLINE=true
WORKDIR /work
LABEL molde.sandbox=1
";

/// A built sandbox image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxImage {
    /// The local tag, such as `molde-sandbox:1.100.0-3f2a9c1e`.
    pub tag: String,
    /// The base image, such as `rust:1.100.0-slim`.
    pub base: String,
    /// The base image's registry digest, for `run.json`. `None` for a base that was built locally.
    pub base_digest: Option<String>,
}

impl SandboxImage {
    /// The image for Rust `rust_version` (such as `1.100.0`), built if it is not there yet.
    /// Building pulls the base image, which needs network; nothing else in molde's sandboxes does.
    pub fn ensure(docker: &Docker, rust_version: &str) -> Result<Self, SandboxError> {
        let base = format!("rust:{rust_version}-slim");
        let dockerfile = dockerfile(&base);
        let tag = image_tag(&format!("molde-sandbox:{rust_version}"), &dockerfile);
        build(docker, &tag, &dockerfile)?;
        let digest = docker
            .output(
                &[
                    "image",
                    "inspect",
                    "--format",
                    "{{join .RepoDigests \" \"}}",
                    &base,
                ],
                Duration::from_secs(60),
            )
            .ok()
            .and_then(|d| d.split_whitespace().next().map(str::to_owned));
        Ok(Self {
            tag,
            base,
            base_digest: digest,
        })
    }
}

impl SandboxImage {
    /// An image made from this one plus the Dockerfile instructions in `steps` (an agent's CLI,
    /// for instance), built if it is not there yet. Its tag is `<name>:<version>-<hash>`, and it
    /// keeps this image's base for `run.json`. `steps` start as the sandbox user; one that needs
    /// root must switch back with `USER 1000:1000`.
    pub fn derive(&self, docker: &Docker, name: &str, steps: &str) -> Result<Self, SandboxError> {
        let dockerfile = format!("FROM {}\n{}", self.tag, steps);
        let version = self
            .tag
            .split_once(':')
            .map_or("", |(_, v)| v.split('-').next().unwrap_or_default());
        let tag = image_tag(&format!("{name}:{version}"), &dockerfile);
        build(docker, &tag, &dockerfile)?;
        Ok(Self {
            tag,
            base: self.base.clone(),
            base_digest: self.base_digest.clone(),
        })
    }
}

/// Builds `dockerfile` as `<name>:<hash>` unless it exists, and returns the tag.
pub(crate) fn build_if_missing(
    docker: &Docker,
    name: &str,
    dockerfile: &str,
) -> Result<String, SandboxError> {
    let tag = format!("{name}:{:08x}", fnv1a(dockerfile.as_bytes()) as u32);
    build(docker, &tag, dockerfile)?;
    Ok(tag)
}

/// `<prefix>-<hash of the Dockerfile>`: a new Dockerfile gets a new tag.
fn image_tag(prefix: &str, dockerfile: &str) -> String {
    format!("{prefix}-{:08x}", fnv1a(dockerfile.as_bytes()) as u32)
}

fn build(docker: &Docker, tag: &str, dockerfile: &str) -> Result<(), SandboxError> {
    let present = docker
        .output(
            &["image", "inspect", "--format", "{{.Id}}", tag],
            Duration::from_secs(60),
        )
        .is_ok();
    if !present {
        let feed = |w: &mut dyn std::io::Write| w.write_all(dockerfile.as_bytes());
        docker.feed(
            &["build", "--quiet", "--tag", tag, "-"],
            &feed,
            BUILD_TIMEOUT,
        )?;
    }
    Ok(())
}

fn dockerfile(base: &str) -> String {
    DOCKERFILE.replace("{base}", base)
}

/// The version of the host's `rustc`, such as `1.100.0`. Sandboxes use the same version.
pub fn host_rust_version() -> Result<String, SandboxError> {
    let output = Command::new("rustc")
        .arg("--version")
        .output()
        .map_err(|source| SandboxError::Spawn {
            program: "rustc".into(),
            source,
        })?;
    parse_rust_version(&String::from_utf8_lossy(&output.stdout))
}

fn parse_rust_version(text: &str) -> Result<String, SandboxError> {
    // `rustc 1.100.0 (0ef1bc386 2026-11-09)`; nightly and beta builds have no matching image.
    text.split_whitespace()
        .nth(1)
        .filter(|v| {
            let parts: Vec<_> = v.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
        .ok_or_else(|| SandboxError::RustVersion(text.trim().to_owned()))
}

/// 64-bit FNV-1a: a stable hash for image tags.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_versions() {
        assert_eq!(
            parse_rust_version("rustc 1.100.0 (0ef1bc386 2026-11-09)\n").unwrap(),
            "1.100.0"
        );
        assert!(parse_rust_version("rustc 1.101.0-nightly (abc 2026-12-01)").is_err());
        assert!(parse_rust_version("").is_err());
    }

    #[test]
    fn the_dockerfile_matches_the_layout() {
        let text = dockerfile("rust:1.100.0-slim");
        assert!(text.starts_with("FROM rust:1.100.0-slim\n"));
        for dir in [WORKSPACE, TARGET_DIR, VENDOR_DIR, CARGO_HOME] {
            assert!(text.contains(dir), "{dir}");
        }
        assert!(text.contains(&format!("USER {SANDBOX_USER}")));
        assert!(text.contains(&format!("CARGO_HOME={CARGO_HOME}")));
        assert!(text.contains(&format!("CARGO_TARGET_DIR={TARGET_DIR}")));
    }
}
