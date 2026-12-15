//! The `docker` backend: one container per sandbox (ADR-003).

use std::path::Path;
use std::time::Duration;

use crate::SandboxError;
use crate::archive::{self, SKIPPED_TOP, Unpacked, pack_dir, pack_file, workspace_path};
use crate::docker::{self, CLI_TIMEOUT, Docker, capture};
use crate::image::{CARGO_HOME, SANDBOX_USER, TARGET_DIR, VENDOR_DIR, WORKSPACE};
use crate::sandbox::{Network, Ran, SandboxSpec};

/// Extra time a command gets past its timeout before the host kills the container.
const KILL_GRACE: Duration = Duration::from_secs(10);
/// Exit code of `timeout(1)` when the command ran out of time.
const TIMEOUT_EXIT: i32 = 124;

#[derive(Debug)]
pub(crate) struct Container {
    docker: Docker,
    id: String,
}

impl Container {
    pub(crate) fn create(
        docker: &Docker,
        spec: &SandboxSpec<'_>,
        workspace: &Path,
    ) -> Result<Self, SandboxError> {
        if !workspace.is_dir() {
            return Err(SandboxError::Io {
                path: workspace.to_owned(),
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            });
        }
        let id = docker.output(&create_args(spec), CLI_TIMEOUT)?;
        // From here on, drop removes the container if anything fails.
        let container = Self {
            docker: docker.clone(),
            id,
        };
        let feed = |w: &mut dyn std::io::Write| pack_dir(workspace, &SKIPPED_TOP, w);
        container.copy_in(WORKSPACE, &feed)?;
        let config = spec.vendor.map_or_else(
            || offline_only_config().to_owned(),
            |v| v.cargo_config().to_owned(),
        );
        let feed =
            |w: &mut dyn std::io::Write| pack_file(Path::new("config.toml"), config.as_bytes(), w);
        container.copy_in(CARGO_HOME, &feed)?;
        container
            .docker
            .output(&["start", container.id.as_str()], CLI_TIMEOUT)?;
        Ok(container)
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// Runs `argv` as the sandbox user under `timeout(1)`, with a host-side backstop.
    pub(crate) fn run(
        &mut self,
        argv: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&[u8]>,
        budget: Duration,
        cap: usize,
    ) -> Result<Ran, SandboxError> {
        let secs = format!("{:.3}", budget.as_secs_f64());
        let mut args = vec!["exec"];
        if stdin.is_some() {
            args.push("--interactive");
        }
        // `--env NAME` without a value: Docker takes it from the CLI's own environment, so a
        // secret never shows on a command line.
        for (name, _) in env {
            args.extend(["--env", name]);
        }
        args.extend([
            "--user",
            SANDBOX_USER,
            "--workdir",
            WORKSPACE,
            self.id.as_str(),
        ]);
        args.extend(["timeout", "--kill-after=2", secs.as_str()]);
        args.extend(argv);

        let feed_bytes = stdin.unwrap_or_default();
        let feed = |w: &mut dyn std::io::Write| w.write_all(feed_bytes);
        let mut command = self.docker.command(&args);
        command.envs(env.iter().copied());
        let (done, stdout) = docker::run(
            command,
            stdin.is_some().then_some(&feed as &docker::Feed<'_>),
            |out| capture(out, cap),
            budget + KILL_GRACE,
        )?;
        let over = done.timed_out
            || done.code == Some(TIMEOUT_EXIT)
            || (done.code == Some(128 + 9) && done.elapsed >= budget);
        Ok(Ran {
            code: done.code,
            over,
            stdout,
            stderr: done.stderr,
            elapsed: done.elapsed,
        })
    }

    pub(crate) fn read_file(&self, rel: &str, limit: u64) -> Result<Vec<u8>, SandboxError> {
        let path = workspace_path(rel)?;
        let source = format!("{}:{WORKSPACE}/{}", self.id, path.display());
        let args = ["cp", source.as_str(), "-"];
        let (done, bytes) = docker::run(
            self.docker.command(&args),
            None,
            |out| archive::single_file(out, rel, limit),
            CLI_TIMEOUT,
        )?;
        done.success("docker cp")?;
        bytes
    }

    pub(crate) fn write_file(&self, rel: &str, bytes: &[u8]) -> Result<(), SandboxError> {
        let path = workspace_path(rel)?;
        let feed = |w: &mut dyn std::io::Write| pack_file(&path, bytes, w);
        self.copy_in(WORKSPACE, &feed)
    }

    pub(crate) fn export(&self, dest: &Path, limit: u64) -> Result<Unpacked, SandboxError> {
        let source = format!("{}:{WORKSPACE}/.", self.id);
        let args = ["cp", source.as_str(), "-"];
        let (done, unpacked) = docker::run(
            self.docker.command(&args),
            None,
            |out| archive::unpack(out, dest, limit),
            CLI_TIMEOUT,
        )?;
        let unpacked = unpacked?;
        done.success("docker cp")?;
        Ok(unpacked)
    }

    fn copy_in(&self, dir: &str, feed: &docker::Feed<'_>) -> Result<(), SandboxError> {
        let target = format!("{}:{dir}", self.id);
        self.docker
            .feed(
                &["cp", "--archive", "-", target.as_str()],
                feed,
                CLI_TIMEOUT,
            )
            .map(drop)
    }

    /// Kills every process and starts the container again.
    pub(crate) fn reset(&mut self) -> Result<(), SandboxError> {
        self.docker
            .output(&["restart", "-t", "0", self.id.as_str()], CLI_TIMEOUT)
            .map(drop)
    }

    /// Stops the container for good.
    pub(crate) fn stop(&mut self) -> Result<(), SandboxError> {
        match self.docker.output(&["kill", self.id.as_str()], CLI_TIMEOUT) {
            Ok(_) => Ok(()),
            Err(e) => match self.running() {
                Ok(false) => Ok(()),
                _ => Err(e),
            },
        }
    }

    fn running(&self) -> Result<bool, SandboxError> {
        let args = [
            "inspect",
            "--format",
            "{{.State.Running}}",
            self.id.as_str(),
        ];
        Ok(self.docker.output(&args, CLI_TIMEOUT)? == "true")
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let args = ["rm", "--force", "--volumes", self.id.as_str()];
        let _ = docker::run(self.docker.command(&args), None, |_| (), CLI_TIMEOUT);
    }
}

/// Cargo configuration for a sandbox without vendored dependencies.
fn offline_only_config() -> &'static str {
    "[net]\noffline = true\n"
}

/// The `docker create` arguments of a sandbox. Its isolation is all here.
pub(crate) fn create_args(spec: &SandboxSpec<'_>) -> Vec<String> {
    let limits = &spec.limits;
    let mut args: Vec<String> = [
        "create",
        "--label",
        "molde.sandbox=1",
        "--user",
        SANDBOX_USER,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--read-only",
        "--init",
        "--hostname",
        "sandbox",
    ]
    .map(String::from)
    .into();
    match spec.network {
        Network::None => args.extend(["--network", "none"].map(String::from)),
        Network::Egress(proxy) => {
            args.extend(["--network".into(), proxy.network().to_owned()]);
            // Both spellings: tools disagree on which one they read.
            for name in ["HTTPS_PROXY", "https_proxy"] {
                args.extend(["--env".into(), format!("{name}={}", proxy.url())]);
            }
        }
    }
    args.push("--tmpfs".into());
    args.push(format!("/tmp:rw,nosuid,nodev,size={}", limits.tmp_bytes));
    args.push(format!("--cpus={}", limits.cpus));
    args.push(format!("--memory={}", limits.memory_bytes));
    // Equal to the memory limit: no swap.
    args.push(format!("--memory-swap={}", limits.memory_bytes));
    args.push(format!("--pids-limit={}", limits.pids));
    // Anonymous volumes: private to this container and removed with it.
    for dir in [WORKSPACE, TARGET_DIR, CARGO_HOME] {
        args.push("--mount".into());
        args.push(format!("type=volume,dst={dir}"));
    }
    if let Some(vendor) = spec.vendor {
        args.push("--mount".into());
        args.push(format!(
            "type=volume,src={},dst={VENDOR_DIR},readonly",
            vendor.name()
        ));
    }
    args.push(spec.image.tag.clone());
    args.extend(["sleep", "infinity"].map(String::from));
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::SandboxImage;
    use crate::sandbox::Limits;

    #[test]
    fn containers_are_created_isolated() {
        let image = SandboxImage {
            tag: "molde-sandbox:test".into(),
            base: "rust:1.100.0-slim".into(),
            base_digest: None,
        };
        let spec = SandboxSpec {
            image: &image,
            vendor: None,
            network: Network::None,
            limits: Limits::default(),
            wall: Duration::from_secs(60),
        };
        let args = create_args(&spec).join(" ");
        for flag in [
            "--network none",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--read-only",
            "--user 1000:1000",
            "--memory=4294967296",
            "--memory-swap=4294967296",
            "--pids-limit=512",
            "--cpus=2",
            "type=volume,dst=/work",
            "type=volume,dst=/target",
        ] {
            assert!(args.contains(flag), "missing {flag} in {args}");
        }
        // Nothing from the host: no bind mounts, no environment, no privileges.
        for flag in [
            "type=bind",
            "--volume",
            "-v ",
            "--env",
            "-e ",
            "--privileged",
            "--cap-add",
        ] {
            assert!(!args.contains(flag), "unexpected {flag} in {args}");
        }
        assert!(args.ends_with("molde-sandbox:test sleep infinity"));
    }
}
