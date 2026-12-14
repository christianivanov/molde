//! One isolated workspace: a container with a fresh copy of the blank crate.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::SandboxError;
use crate::archive::{self, SKIPPED_TOP, Unpacked, pack_dir, pack_file, workspace_path};
use crate::docker::{self, CLI_TIMEOUT, Captured, Docker, capture};
use crate::error::io_err;
use crate::image::{CARGO_HOME, SANDBOX_USER, SandboxImage, TARGET_DIR, VENDOR_DIR, WORKSPACE};
use crate::vendor::VendorVolume;

/// Resource limits of one sandbox.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// CPUs the container may use.
    pub cpus: f64,
    /// Memory, swap excluded. A process that goes over is killed.
    pub memory_bytes: u64,
    /// Processes and threads alive at once, against fork bombs.
    pub pids: u32,
    /// Size of `/tmp`, which lives in memory.
    pub tmp_bytes: u64,
    /// Stdout and stderr kept per command (the end of each).
    pub output_bytes: usize,
    /// Most bytes copied out of the workspace.
    pub export_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cpus: 2.0,
            memory_bytes: 4 << 30,
            pids: 512,
            tmp_bytes: 512 << 20,
            output_bytes: 1 << 20,
            export_bytes: 256 << 20,
        }
    }
}

/// What a sandbox is made from.
#[derive(Debug, Clone, Copy)]
pub struct SandboxSpec<'a> {
    pub image: &'a SandboxImage,
    /// Vendored dependencies; `None` for a crate without any.
    pub vendor: Option<&'a VendorVolume>,
    pub limits: Limits,
    /// Wall-clock budget of the whole sandbox (`rebuild.max_wall_secs`). When it runs out the
    /// container is stopped; the workspace can still be read and exported.
    pub wall: Duration,
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecStatus {
    /// It exited with this code. Killed by a signal (out of memory, for one) shows as 128 + signal.
    Exited(i32),
    /// It ran past its own timeout and was killed.
    TimedOut,
    /// The sandbox's wall-clock budget ran out, before or during the command. The container is
    /// stopped and runs nothing more.
    Expired,
}

/// The result of [`Sandbox::exec`].
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub status: ExecStatus,
    pub stdout: Captured,
    pub stderr: Captured,
    pub elapsed: Duration,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.status == ExecStatus::Exited(0)
    }
}

/// Extra time a command gets past its timeout before the host kills the container.
const KILL_GRACE: Duration = Duration::from_secs(10);
/// Exit code of `timeout(1)` when the command ran out of time.
const TIMEOUT_EXIT: i32 = 124;

/// An isolated workspace (ADR-003): a container with no network, no capabilities, a read-only
/// root filesystem and resource limits, running as an unprivileged user. It holds a copy of one
/// directory and, optionally, vendored dependencies; nothing from the host is mounted, and no
/// host environment variable is passed. Every command starts with no process left over from the
/// previous one. The container and its volumes are removed on drop.
#[derive(Debug)]
pub struct Sandbox {
    docker: Docker,
    container: String,
    deadline: Instant,
    limits: Limits,
    stopped: bool,
}

impl Sandbox {
    /// Creates a sandbox whose workspace is a copy of `workspace` (a blank crate). Only that
    /// directory is copied, without `target/` or `.git`; symbolic links in it are left out.
    pub fn create(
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
        let args = create_args(spec);
        let container = docker.output(&args, CLI_TIMEOUT)?;
        let mut sandbox = Self {
            docker: docker.clone(),
            container,
            deadline: Instant::now() + spec.wall,
            limits: spec.limits,
            stopped: true,
        };
        let feed = |w: &mut dyn std::io::Write| pack_dir(workspace, &SKIPPED_TOP, w);
        sandbox.copy_in(WORKSPACE, &feed)?;
        let config = spec.vendor.map_or_else(
            || offline_only_config().to_owned(),
            |v| v.cargo_config().to_owned(),
        );
        let feed =
            |w: &mut dyn std::io::Write| pack_file(Path::new("config.toml"), config.as_bytes(), w);
        sandbox.copy_in(CARGO_HOME, &feed)?;
        sandbox
            .docker
            .output(&["start", sandbox.container.as_str()], CLI_TIMEOUT)?;
        sandbox.stopped = false;
        Ok(sandbox)
    }

    /// The container's id.
    pub fn id(&self) -> &str {
        &self.container
    }

    /// Time left on the wall-clock budget.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Whether the wall-clock budget has run out.
    pub fn expired(&self) -> bool {
        self.remaining().is_zero()
    }

    /// Runs `argv` in the workspace, as the sandbox user, killing it after `timeout` or when the
    /// wall-clock budget runs out, whichever comes first. `stdin` is fed to it, if given.
    /// Afterwards the container is restarted, so nothing it left running survives; files in the
    /// workspace, the target directory and `CARGO_HOME` persist, `/tmp` does not.
    pub fn exec(
        &mut self,
        argv: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<ExecOutput, SandboxError> {
        if argv.is_empty() {
            return Err(SandboxError::EmptyCommand);
        }
        if self.stopped || self.expired() {
            self.stop()?;
            return Ok(ExecOutput {
                status: ExecStatus::Expired,
                stdout: Captured::default(),
                stderr: Captured::default(),
                elapsed: Duration::ZERO,
            });
        }
        let budget = timeout.min(self.remaining());
        let cut_by_wall = budget < timeout;
        // `timeout 0` would mean no timeout at all.
        if budget < Duration::from_millis(1) {
            let status = if cut_by_wall {
                self.stop()?;
                ExecStatus::Expired
            } else {
                ExecStatus::TimedOut
            };
            return Ok(ExecOutput {
                status,
                stdout: Captured::default(),
                stderr: Captured::default(),
                elapsed: Duration::ZERO,
            });
        }
        let secs = format!("{:.3}", budget.as_secs_f64());
        let mut args = vec!["exec"];
        if stdin.is_some() {
            args.push("--interactive");
        }
        args.extend([
            "--user",
            SANDBOX_USER,
            "--workdir",
            WORKSPACE,
            self.container.as_str(),
        ]);
        args.extend(["timeout", "--kill-after=2", secs.as_str()]);
        args.extend(argv);

        let cap = self.limits.output_bytes;
        let feed_bytes = stdin.unwrap_or_default();
        let feed = |w: &mut dyn std::io::Write| w.write_all(feed_bytes);
        let (done, stdout) = docker::run(
            self.docker.command(&args),
            stdin.is_some().then_some(&feed as &docker::Feed<'_>),
            |out| capture(out, cap),
            budget + KILL_GRACE,
        )?;

        let over = done.timed_out
            || done.code == Some(TIMEOUT_EXIT)
            || (done.code == Some(128 + 9) && done.elapsed >= budget);
        let status = match done.code {
            _ if over && cut_by_wall => ExecStatus::Expired,
            Some(code) if !over => ExecStatus::Exited(code),
            _ => ExecStatus::TimedOut,
        };
        if self.expired() {
            self.stop()?;
        } else {
            self.reset()?;
        }
        Ok(ExecOutput {
            status,
            stdout,
            stderr: done.stderr,
            elapsed: done.elapsed,
        })
    }

    /// Reads a file of the workspace, at most `limit` bytes. Works after the budget ran out.
    pub fn read_file(&self, rel: &str, limit: u64) -> Result<Vec<u8>, SandboxError> {
        let path = workspace_path(rel)?;
        let source = format!("{}:{WORKSPACE}/{}", self.container, path.display());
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

    /// Writes a file of the workspace, creating its directories.
    pub fn write_file(&self, rel: &str, bytes: &[u8]) -> Result<(), SandboxError> {
        let path = workspace_path(rel)?;
        let feed = |w: &mut dyn std::io::Write| pack_file(&path, bytes, w);
        self.copy_in(WORKSPACE, &feed)
    }

    /// Copies the workspace out into `dest`, which must not exist or be empty. Only regular
    /// files and directories come out, within [`Limits::export_bytes`]. Works after the budget ran out.
    pub fn export(&self, dest: &Path) -> Result<Unpacked, SandboxError> {
        if dest.exists() {
            if std::fs::read_dir(dest)
                .map_err(io_err(dest))?
                .next()
                .is_some()
            {
                return Err(SandboxError::NotEmpty(dest.to_owned()));
            }
        } else {
            std::fs::create_dir_all(dest).map_err(io_err(dest))?;
        }
        let source = format!("{}:{WORKSPACE}/.", self.container);
        let args = ["cp", source.as_str(), "-"];
        let limit = self.limits.export_bytes;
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
        let target = format!("{}:{dir}", self.container);
        self.docker
            .feed(
                &["cp", "--archive", "-", target.as_str()],
                feed,
                CLI_TIMEOUT,
            )
            .map(drop)
    }

    /// Kills every process and starts the container again.
    fn reset(&mut self) -> Result<(), SandboxError> {
        self.docker.output(
            &["restart", "-t", "0", self.container.as_str()],
            CLI_TIMEOUT,
        )?;
        Ok(())
    }

    /// Stops the container for good.
    fn stop(&mut self) -> Result<(), SandboxError> {
        if !self.stopped {
            self.docker
                .output(&["kill", self.container.as_str()], CLI_TIMEOUT)
                .or_else(|e| match self.running() {
                    Ok(false) => Ok(String::new()),
                    _ => Err(e),
                })?;
            self.stopped = true;
        }
        Ok(())
    }

    fn running(&self) -> Result<bool, SandboxError> {
        let args = [
            "inspect",
            "--format",
            "{{.State.Running}}",
            self.container.as_str(),
        ];
        Ok(self.docker.output(&args, CLI_TIMEOUT)? == "true")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let args = ["rm", "--force", "--volumes", self.container.as_str()];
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
        "--network",
        "none",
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
