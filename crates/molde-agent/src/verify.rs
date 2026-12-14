//! molde's own check of a rebuild: it compiles, and it passes the visible tests.

use std::time::Duration;

use molde_core::run::RebuildStatus;
use molde_sandbox::{ExecOutput, ExecStatus, Sandbox, SandboxError};

/// How a rebuild did on the visible tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// `PassedVisible`, `FailedVisible`, `DidNotCompile` or `Timeout`.
    pub status: RebuildStatus,
    /// The lines that say why: Cargo's errors or the test results.
    pub summary: String,
}

/// Builds the crate and its tests in `sandbox`, then runs the tests. Each step may take `timeout`.
pub fn verify(sandbox: &mut Sandbox, timeout: Duration) -> Result<Verification, SandboxError> {
    let build = sandbox.exec(&["cargo", "test", "--no-run", "--quiet"], None, timeout)?;
    if !build.success() {
        let status = if ran_out(&build) {
            RebuildStatus::Timeout
        } else {
            RebuildStatus::DidNotCompile
        };
        return Ok(Verification {
            status,
            summary: summarize(&build),
        });
    }
    let test = sandbox.exec(&["cargo", "test", "--no-fail-fast"], None, timeout)?;
    let status = if test.success() {
        RebuildStatus::PassedVisible
    } else if ran_out(&test) {
        RebuildStatus::Timeout
    } else {
        RebuildStatus::FailedVisible
    };
    Ok(Verification {
        status,
        summary: summarize(&test),
    })
}

fn ran_out(output: &ExecOutput) -> bool {
    matches!(output.status, ExecStatus::TimedOut | ExecStatus::Expired)
}

/// Most lines kept in a summary.
const SUMMARY_LINES: usize = 20;

fn summarize(output: &ExecOutput) -> String {
    let text = format!("{}\n{}", output.stdout.text(), output.stderr.text());
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|l| {
            l.starts_with("error")
                || l.starts_with("test result:")
                || l.starts_with("---- ")
                || l.contains("FAILED")
        })
        .collect();
    lines.dedup();
    lines.truncate(SUMMARY_LINES);
    let mut summary = lines.join("\n");
    match output.status {
        ExecStatus::TimedOut => summary.push_str("\n(timed out)"),
        ExecStatus::Expired => summary.push_str("\n(wall-clock budget exhausted)"),
        ExecStatus::Exited(_) => {}
    }
    summary.trim().to_owned()
}
