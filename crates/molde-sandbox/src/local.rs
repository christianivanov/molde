//! The `none` backend: a temporary directory on the host, without isolation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::SandboxError;
use crate::archive::{SKIPPED_TOP, Unpacked, pack_dir, unpack, workspace_path};
use crate::docker::{self, Captured, capture};
use crate::error::io_err;
use crate::sandbox::{Limits, Ran};

/// Host variables a local command keeps: enough to find the toolchain, nothing else.
const KEPT_ENV: [&str; 7] = [
    "PATH",
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "TMPDIR",
    "LANG",
];

#[derive(Debug)]
pub(crate) struct Local {
    work: tempfile::TempDir,
    target: tempfile::TempDir,
}

impl Local {
    pub(crate) fn create(workspace: &Path, limits: &Limits) -> Result<Self, SandboxError> {
        let temp = |prefix: &str| {
            tempfile::Builder::new()
                .prefix(prefix)
                .tempdir()
                .map_err(io_err(std::env::temp_dir()))
        };
        let local = Self {
            work: temp("molde-work-")?,
            target: temp("molde-target-")?,
        };
        let mut archive = Vec::new();
        pack_dir(workspace, &SKIPPED_TOP, &mut archive).map_err(io_err(workspace))?;
        unpack(&archive[..], local.work.path(), limits.export_bytes)?;
        Ok(local)
    }

    pub(crate) fn workspace(&self) -> &Path {
        self.work.path()
    }

    pub(crate) fn run(
        &mut self,
        argv: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&[u8]>,
        budget: Duration,
        cap: usize,
    ) -> Result<Ran, SandboxError> {
        let mut command = Command::new(argv[0]);
        command
            .args(&argv[1..])
            .current_dir(self.work.path())
            .env_clear()
            .env("CARGO_TARGET_DIR", self.target.path())
            .env("CARGO_NET_OFFLINE", "true");
        for key in KEPT_ENV {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.envs(env.iter().copied());
        let feed_bytes = stdin.unwrap_or_default();
        let feed = |w: &mut dyn io::Write| w.write_all(feed_bytes);
        let feed = stdin.is_some().then_some(&feed as &docker::Feed<'_>);
        match docker::run_group(command, feed, |out| capture(out, cap), budget) {
            Ok((done, stdout)) => Ok(Ran {
                code: done.code,
                over: done.timed_out,
                stdout,
                stderr: done.stderr,
                elapsed: done.elapsed,
            }),
            // As a shell would report it.
            Err(SandboxError::Spawn { program, source })
                if source.kind() == io::ErrorKind::NotFound =>
            {
                Ok(Ran {
                    code: Some(127),
                    over: false,
                    stdout: Captured::default(),
                    stderr: Captured {
                        bytes: format!("{program}: command not found\n").into_bytes(),
                        truncated: false,
                    },
                    elapsed: Duration::ZERO,
                })
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn read_file(&self, rel: &str, limit: u64) -> Result<Vec<u8>, SandboxError> {
        let path = self.inside(rel)?;
        let meta = fs::symlink_metadata(&path).map_err(io_err(&path))?;
        if !meta.is_file() {
            return Err(SandboxError::NotAFile(rel.to_owned()));
        }
        if meta.len() > limit {
            return Err(SandboxError::TooLarge {
                what: rel.to_owned(),
                limit,
            });
        }
        fs::read(&path).map_err(io_err(&path))
    }

    pub(crate) fn write_file(&self, rel: &str, bytes: &[u8]) -> Result<(), SandboxError> {
        let path = self.inside(rel)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
            return Err(SandboxError::NotAFile(rel.to_owned()));
        }
        fs::write(&path, bytes).map_err(io_err(&path))
    }

    pub(crate) fn export(&self, dest: &Path, limit: u64) -> Result<Unpacked, SandboxError> {
        let mut archive = Vec::new();
        pack_dir(self.work.path(), &SKIPPED_TOP, &mut archive).map_err(io_err(self.work.path()))?;
        unpack(&archive[..], dest, limit)
    }

    /// `rel` inside the workspace, refusing a path through a symbolic link.
    fn inside(&self, rel: &str) -> Result<PathBuf, SandboxError> {
        let rel_path = workspace_path(rel)?;
        let mut path = self.work.path().to_owned();
        let mut parts = rel_path.components().peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            if parts.peek().is_some()
                && fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(SandboxError::BadPath(rel.to_owned()));
            }
        }
        Ok(path)
    }
}
