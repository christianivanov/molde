//! Runs the `docker` CLI with deadlines and bounded output.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::SandboxError;

/// Deadline for short Docker commands (create, cp, kill, inspect...).
pub(crate) const CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// How much of a command's stderr is kept when it fails.
const ERROR_TAIL: usize = 16 * 1024;

/// The `docker` CLI. It talks to whichever daemon the host's Docker context points at (Docker
/// Desktop, colima, a Linux daemon). Only the CLI sees the host environment: containers get none of it.
#[derive(Debug, Clone)]
pub struct Docker {
    program: PathBuf,
}

impl Default for Docker {
    fn default() -> Self {
        Self::new()
    }
}

impl Docker {
    /// The `docker` on `PATH`.
    pub fn new() -> Self {
        Self::with_program("docker")
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// The daemon's version, or [`SandboxError::DockerUnavailable`] if no daemon answers.
    pub fn check(&self) -> Result<String, SandboxError> {
        let args = ["version", "--format", "{{.Server.Version}}"];
        match self.output(&args, Duration::from_secs(30)) {
            Ok(version) if !version.is_empty() => Ok(version),
            Ok(_) => Err(SandboxError::DockerUnavailable {
                detail: "no server version".into(),
            }),
            Err(SandboxError::Command { detail, .. }) => {
                Err(SandboxError::DockerUnavailable { detail })
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn command<S: AsRef<OsStr>>(&self, args: &[S]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(args);
        command
    }

    /// Runs a command that must succeed and returns its trimmed stdout.
    pub(crate) fn output<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        limit: Duration,
    ) -> Result<String, SandboxError> {
        let (done, stdout) = run(self.command(args), None, |out| capture(out, 1 << 20), limit)?;
        done.success(&describe(args))?;
        Ok(String::from_utf8_lossy(&stdout.bytes).trim().to_owned())
    }

    /// Runs a command that must succeed, feeding it `feed` on stdin.
    pub(crate) fn feed<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        feed: &Feed<'_>,
        limit: Duration,
    ) -> Result<String, SandboxError> {
        let (done, stdout) = run(
            self.command(args),
            Some(feed),
            |out| capture(out, 1 << 20),
            limit,
        )?;
        done.success(&describe(args))?;
        Ok(String::from_utf8_lossy(&stdout.bytes).trim().to_owned())
    }
}

/// Writes a command's stdin.
pub(crate) type Feed<'a> = dyn Fn(&mut dyn Write) -> io::Result<()> + Sync + 'a;

pub(crate) fn describe<S: AsRef<OsStr>>(args: &[S]) -> String {
    let words: Vec<_> = args
        .iter()
        .take(2)
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect();
    format!("docker {}", words.join(" "))
}

/// The end of a command's output, at most a given number of bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Captured {
    pub bytes: Vec<u8>,
    /// Earlier output was dropped.
    pub truncated: bool,
}

impl Captured {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

/// Reads `reader` to its end, keeping the last `cap` bytes.
pub(crate) fn capture(mut reader: impl Read, cap: usize) -> Captured {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > cap.saturating_mul(2).max(chunk.len()) {
                    kept.drain(..kept.len() - cap);
                    truncated = true;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if kept.len() > cap {
        kept.drain(..kept.len() - cap);
        truncated = true;
    }
    Captured {
        bytes: kept,
        truncated,
    }
}

/// A process's exit code, or 128 + the signal that killed it.
fn exit_code(status: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().or_else(|| status.signal().map(|s| 128 + s))
    }
    #[cfg(not(unix))]
    {
        status.code()
    }
}

/// How a command ended.
#[derive(Debug)]
pub(crate) struct Done {
    /// `None` if it was killed at the deadline. A process killed by a signal reports
    /// 128 + the signal, as shells and `docker exec` do.
    pub code: Option<i32>,
    pub stderr: Captured,
    pub timed_out: bool,
    pub elapsed: Duration,
    /// Writing stdin failed.
    pub feed_error: Option<io::Error>,
}

impl Done {
    pub(crate) fn success(&self, command: &str) -> Result<(), SandboxError> {
        if self.timed_out {
            return Err(SandboxError::CommandTimeout {
                command: command.to_owned(),
                secs: self.elapsed.as_secs(),
            });
        }
        if self.code != Some(0) {
            let status = self
                .code
                .map_or_else(|| "killed".to_owned(), |c| format!("exit code {c}"));
            return Err(SandboxError::Command {
                command: command.to_owned(),
                detail: format!("{status}: {}", self.stderr.text().trim()),
            });
        }
        if let Some(e) = &self.feed_error {
            return Err(SandboxError::Command {
                command: command.to_owned(),
                detail: format!("writing its input: {e}"),
            });
        }
        Ok(())
    }
}

/// Runs `command`, feeding stdin from `feed` and handing stdout to `read`, both on their own
/// threads. The command is killed at `limit`. Stderr keeps its last 16 KiB.
pub(crate) fn run<T: Send>(
    command: Command,
    feed: Option<&Feed<'_>>,
    read: impl FnOnce(ChildStdout) -> T + Send,
    limit: Duration,
) -> Result<(Done, T), SandboxError> {
    run_inner(command, feed, read, limit, false)
}

/// Like [`run`], with the command in a process group of its own that is killed, with everything
/// left in it, when the command ends or times out. A process that starts its own session escapes.
#[cfg(unix)]
pub(crate) fn run_group<T: Send>(
    command: Command,
    feed: Option<&Feed<'_>>,
    read: impl FnOnce(ChildStdout) -> T + Send,
    limit: Duration,
) -> Result<(Done, T), SandboxError> {
    run_inner(command, feed, read, limit, true)
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn run_inner<T: Send>(
    mut command: Command,
    feed: Option<&Feed<'_>>,
    read: impl FnOnce(ChildStdout) -> T + Send,
    limit: Duration,
    group: bool,
) -> Result<(Done, T), SandboxError> {
    #[cfg(unix)]
    if group {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(if feed.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let start = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|source| SandboxError::Spawn { program, source })?;
    let stdin = child.stdin.take();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(SandboxError::Archive(io::Error::other("missing pipes")));
    };
    thread::scope(|scope| {
        let feeder = scope.spawn(move || -> Option<io::Error> {
            let (Some(feed), Some(mut stdin)) = (feed, stdin) else {
                return None;
            };
            let result = feed(&mut stdin).and_then(|()| stdin.flush());
            drop(stdin);
            result.err()
        });
        let reader = scope.spawn(move || read(stdout));
        let errors = scope.spawn(move || capture(stderr, ERROR_TAIL));

        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if start.elapsed() >= limit => {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => {
                    let _ = child.kill();
                    break child.wait().ok();
                }
            }
        };
        let elapsed = start.elapsed();
        #[cfg(unix)]
        if group {
            kill_group(child.id());
        }
        let feed_error = feeder.join().ok().flatten();
        let output = reader
            .join()
            .map_err(|_| SandboxError::Archive(io::Error::other("reader thread panicked")))?;
        let stderr = errors.join().unwrap_or_default();
        let done = Done {
            code: if timed_out {
                None
            } else {
                status.and_then(exit_code)
            },
            stderr,
            timed_out,
            elapsed,
            feed_error,
        };
        Ok((done, output))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_keeps_the_tail() {
        let input: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let kept = capture(&input[..], 1000);
        assert!(kept.truncated);
        assert_eq!(kept.bytes, input[input.len() - 1000..]);

        let short = capture(&b"hello"[..], 1000);
        assert!(!short.truncated);
        assert_eq!(short.text(), "hello");
    }

    #[test]
    fn commands_are_killed_at_their_deadline() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 5"]);
        let (done, _) = run(
            command,
            None,
            |out| capture(out, 10),
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(done.timed_out);
        assert!(done.elapsed < Duration::from_secs(4));
        assert!(done.success("sleep").is_err());
    }

    #[test]
    fn stdin_and_stdout_are_streamed() {
        let mut command = Command::new("cat");
        command.arg("-");
        let feed = |w: &mut dyn Write| w.write_all(b"through the pipe");
        let (done, out) = run(
            command,
            Some(&feed),
            |out| capture(out, 100),
            Duration::from_secs(10),
        )
        .unwrap();
        done.success("cat").unwrap();
        assert_eq!(out.text(), "through the pipe");
    }

    #[test]
    fn failures_carry_stderr() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo nope >&2; exit 3"]);
        let (done, _) = run(
            command,
            None,
            |out| capture(out, 10),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(done.code, Some(3));
        let err = done.success("sh").unwrap_err().to_string();
        assert!(err.contains("exit code 3") && err.contains("nope"), "{err}");
    }
}
