//! One workspace for one rebuild: a fresh copy of the blank crate, in a container or, without
//! isolation, in a local directory.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::SandboxError;
use crate::archive::Unpacked;
use crate::container::Container;
use crate::docker::{Captured, Docker};
use crate::egress::EgressProxy;
use crate::image::SandboxImage;
use crate::local::Local;
use crate::vendor::VendorVolume;

/// Resource limits of one sandbox. The local backend enforces only the output and export limits.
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

/// What a Docker sandbox can reach.
#[derive(Debug, Clone, Copy, Default)]
pub enum Network<'a> {
    /// Nothing at all: the execution sandbox, and agents whose tools molde runs for them.
    #[default]
    None,
    /// Only the hosts an egress proxy lets through, with `HTTPS_PROXY` pointing at it: a rebuild
    /// sandbox whose agent runs inside it and must reach its API (ADR-003).
    Egress(&'a EgressProxy),
}

/// What a Docker sandbox is made from.
#[derive(Debug, Clone, Copy)]
pub struct SandboxSpec<'a> {
    pub image: &'a SandboxImage,
    /// Vendored dependencies; `None` for a crate without any.
    pub vendor: Option<&'a VendorVolume>,
    pub network: Network<'a>,
    pub limits: Limits,
    /// Wall-clock budget of the whole sandbox (`rebuild.max_wall_secs`). When it runs out the
    /// sandbox stops running commands; the workspace can still be read and exported.
    pub wall: Duration,
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecStatus {
    /// It exited with this code. Killed by a signal (out of memory, for one) shows as 128 + signal.
    Exited(i32),
    /// It ran past its own timeout and was killed.
    TimedOut,
    /// The sandbox's wall-clock budget ran out, before or during the command. The sandbox runs
    /// nothing more.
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

    fn not_run(status: ExecStatus) -> Self {
        Self {
            status,
            stdout: Captured::default(),
            stderr: Captured::default(),
            elapsed: Duration::ZERO,
        }
    }
}

/// How a backend's command ended, before the sandbox's own bookkeeping.
pub(crate) struct Ran {
    pub code: Option<i32>,
    /// It ran out of time.
    pub over: bool,
    pub stdout: Captured,
    pub stderr: Captured,
    pub elapsed: Duration,
}

#[derive(Debug)]
enum Backend {
    Docker(Container),
    Local(Local),
}

/// A workspace for one rebuild, holding a copy of one directory (the blank crate).
///
/// - [`Sandbox::docker`] isolates it (ADR-003): a container with no network, no capabilities, a
///   read-only root filesystem and resource limits, running as an unprivileged user. Nothing
///   from the host is mounted and no host environment variable is passed. Every command starts
///   with no process left over from the previous one.
/// - [`Sandbox::local`] does not: commands run on the host, in a temporary directory, with a
///   reduced environment. It is for developing molde and for `MockAgent`, which runs nothing
///   the agent wrote. `backend = "none"`.
///
/// Both remove what they created on drop.
#[derive(Debug)]
pub struct Sandbox {
    backend: Backend,
    deadline: Instant,
    limits: Limits,
    stopped: bool,
}

impl Sandbox {
    /// A container whose workspace is a copy of `workspace`. Only that directory is copied,
    /// without `target/` or `.git`; symbolic links in it are left out.
    pub fn docker(
        docker: &Docker,
        spec: &SandboxSpec<'_>,
        workspace: &Path,
    ) -> Result<Self, SandboxError> {
        let deadline = Instant::now() + spec.wall;
        let container = Container::create(docker, spec, workspace)?;
        Ok(Self {
            backend: Backend::Docker(container),
            deadline,
            limits: spec.limits,
            stopped: false,
        })
    }

    /// A temporary directory on the host holding a copy of `workspace`, copied as for
    /// [`Sandbox::docker`]. **No isolation**: commands see the host's files and network.
    pub fn local(workspace: &Path, limits: Limits, wall: Duration) -> Result<Self, SandboxError> {
        let deadline = Instant::now() + wall;
        let local = Local::create(workspace, &limits)?;
        Ok(Self {
            backend: Backend::Local(local),
            deadline,
            limits,
            stopped: false,
        })
    }

    /// Whether commands run isolated from the host.
    pub fn isolated(&self) -> bool {
        matches!(self.backend, Backend::Docker(_))
    }

    /// The container's id, or the local workspace's path.
    pub fn id(&self) -> String {
        match &self.backend {
            Backend::Docker(c) => c.id().to_owned(),
            Backend::Local(l) => l.workspace().display().to_string(),
        }
    }

    /// Time left on the wall-clock budget.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Whether the wall-clock budget has run out.
    pub fn expired(&self) -> bool {
        self.remaining().is_zero()
    }

    /// Runs `argv` in the workspace, killing it after `timeout` or when the wall-clock budget
    /// runs out, whichever comes first. `stdin` is fed to it, if given. Nothing it started
    /// outlives it (in a container; locally, a process that starts its own session escapes).
    /// Files in the workspace and the build output persist between commands.
    pub fn exec(
        &mut self,
        argv: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<ExecOutput, SandboxError> {
        self.exec_env(argv, &[], stdin, timeout)
    }

    /// Like [`Sandbox::exec`], with environment variables for this command only, such as an
    /// agent's credential. In a container, the values travel through the environment of the
    /// `docker` CLI, never on its command line, and later commands do not see them.
    pub fn exec_env(
        &mut self,
        argv: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<ExecOutput, SandboxError> {
        if argv.is_empty() {
            return Err(SandboxError::EmptyCommand);
        }
        if let Some((name, _)) = env.iter().find(|(name, _)| !valid_env_name(name)) {
            return Err(SandboxError::BadEnvName((*name).to_owned()));
        }
        if self.stopped || self.expired() {
            self.stop()?;
            return Ok(ExecOutput::not_run(ExecStatus::Expired));
        }
        let budget = timeout.min(self.remaining());
        let cut_by_wall = budget < timeout;
        // `timeout 0` would mean no timeout at all.
        if budget < Duration::from_millis(1) {
            if cut_by_wall {
                self.stop()?;
                return Ok(ExecOutput::not_run(ExecStatus::Expired));
            }
            return Ok(ExecOutput::not_run(ExecStatus::TimedOut));
        }
        let cap = self.limits.output_bytes;
        let ran = match &mut self.backend {
            Backend::Docker(c) => c.run(argv, env, stdin, budget, cap)?,
            Backend::Local(l) => l.run(argv, env, stdin, budget, cap)?,
        };
        let status = match ran.code {
            _ if ran.over && cut_by_wall => ExecStatus::Expired,
            Some(code) if !ran.over => ExecStatus::Exited(code),
            _ => ExecStatus::TimedOut,
        };
        if self.expired() {
            self.stop()?;
        } else if let Backend::Docker(c) = &mut self.backend {
            c.reset()?;
        }
        Ok(ExecOutput {
            status,
            stdout: ran.stdout,
            stderr: ran.stderr,
            elapsed: ran.elapsed,
        })
    }

    /// Reads a file of the workspace, at most `limit` bytes. Works after the budget ran out.
    pub fn read_file(&self, rel: &str, limit: u64) -> Result<Vec<u8>, SandboxError> {
        match &self.backend {
            Backend::Docker(c) => c.read_file(rel, limit),
            Backend::Local(l) => l.read_file(rel, limit),
        }
    }

    /// Writes a file of the workspace, creating its directories.
    pub fn write_file(&self, rel: &str, bytes: &[u8]) -> Result<(), SandboxError> {
        match &self.backend {
            Backend::Docker(c) => c.write_file(rel, bytes),
            Backend::Local(l) => l.write_file(rel, bytes),
        }
    }

    /// Copies the workspace out into `dest`, which must not exist or be empty. Only regular
    /// files and directories come out, within [`Limits::export_bytes`]. Works after the budget
    /// ran out.
    pub fn export(&self, dest: &Path) -> Result<Unpacked, SandboxError> {
        crate::archive::prepare_dest(dest)?;
        let limit = self.limits.export_bytes;
        match &self.backend {
            Backend::Docker(c) => c.export(dest, limit),
            Backend::Local(l) => l.export(dest, limit),
        }
    }

    fn stop(&mut self) -> Result<(), SandboxError> {
        if !self.stopped {
            if let Backend::Docker(c) = &mut self.backend {
                c.stop()?;
            }
            self.stopped = true;
        }
        Ok(())
    }
}

/// A portable environment variable name: letters, digits and `_`, not starting with a digit.
fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
