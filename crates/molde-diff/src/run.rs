//! Builds the harness in the execution sandbox and runs it pair by pair, as its supervisor
//! (ADR-002, OPEN_QUESTIONS Q7).
//!
//! Each (function, rebuild) pair is a process of its own. A pair that kills its process (a
//! stack overflow, an abort, `process::exit`) does not take the others down: molde reads the
//! progress file the harness writes before each call, and records which call died, on which
//! input.

use std::path::Path;
use std::time::Duration;

use molde_sandbox::{ExecOutput, ExecStatus, Sandbox};

use crate::DiffError;
use crate::result::{Outcome, PairRun, Side};

/// Where the harness notes the call it is about to make, in its directory.
pub const PROGRESS_FILE: &str = "molde-progress.txt";
/// The longest the harness may take to build: every crate and proptest, from scratch.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Time allowed to a pair on top of its calls' deadlines: startup and Cargo's checks.
const PAIR_OVERHEAD: Duration = Duration::from_secs(120);

/// The longest a pair may take: every call of every case at its deadline, plus overhead.
pub fn pair_limit(cases: u32, timeout_ms: u64) -> Duration {
    PAIR_OVERHEAD + Duration::from_millis(timeout_ms.saturating_mul(2 * u64::from(cases)))
}

/// Builds the harness in `sandbox`, whose workspace is the harness directory.
pub fn build(sandbox: &mut Sandbox) -> Result<(), DiffError> {
    let out = sandbox.exec(&["cargo", "build", "--quiet"], None, BUILD_TIMEOUT)?;
    if out.success() {
        Ok(())
    } else {
        Err(DiffError::Build(tail(&out.stderr.text(), 30)))
    }
}

/// Downloads the harness's dependencies on the host (`cargo fetch`, which writes `Cargo.lock`),
/// for a sandbox that builds offline from the host's Cargo cache (`backend = "none"`).
pub fn fetch_dependencies(harness: &Path) -> Result<(), DiffError> {
    let out = std::process::Command::new("cargo")
        .args(["fetch", "--quiet"])
        .current_dir(harness)
        .output()
        .map_err(|e| crate::io(harness, e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(DiffError::Build(tail(
            &String::from_utf8_lossy(&out.stderr),
            10,
        )))
    }
}

/// The seed of a pair's generator: the run's seed, the function and the rebuild, mixed (FNV-1a).
pub fn pair_seed(run_seed: u64, path: &str, rebuild: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let bytes = run_seed
        .to_le_bytes()
        .into_iter()
        .chain(path.bytes())
        .chain([0])
        .chain(rebuild.bytes());
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// What a pair is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairArgs<'a> {
    /// The target's index in the harness.
    pub target: usize,
    pub rebuild: &'a str,
    pub cases: u32,
    pub seed: u64,
    pub timeout_ms: u64,
}

/// Runs one pair in `sandbox`, after [`build`].
pub fn run_pair(sandbox: &mut Sandbox, args: PairArgs<'_>) -> Result<PairRun, DiffError> {
    let values = [
        args.target.to_string(),
        args.rebuild.to_owned(),
        args.cases.to_string(),
        args.seed.to_string(),
        args.timeout_ms.to_string(),
        PROGRESS_FILE.to_owned(),
    ];
    let mut argv = vec!["cargo", "run", "--quiet", "--"];
    argv.extend(values.iter().map(String::as_str));
    let out = sandbox.exec(&argv, None, pair_limit(args.cases, args.timeout_ms))?;
    if let Some(run) = result_line(&out) {
        return Ok(run);
    }
    let progress = sandbox
        .read_file(PROGRESS_FILE, 1 << 20)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Ok(PairRun {
        cases: 0,
        hung: 0,
        outcome: died(&out, &progress),
    })
}

/// The result the harness printed last, if it got that far.
fn result_line(out: &ExecOutput) -> Option<PairRun> {
    out.stdout
        .text()
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str(l).ok())
}

/// The outcome of a pair whose process printed no result.
fn died(out: &ExecOutput, progress: &str) -> Outcome {
    let stderr = tail(&out.stderr.text(), 5);
    let reason = |what: &str| Outcome::Aborted {
        reason: format!("{what}: {stderr}")
            .trim_end_matches([':', ' '])
            .to_owned(),
    };
    match out.status {
        ExecStatus::TimedOut => return reason("the pair ran past its time limit"),
        ExecStatus::Expired => return reason("the diff's wall-clock budget ran out"),
        ExecStatus::Exited(_) => {}
    }
    let Some((side, input)) = progress.split_once('\n') else {
        return reason("the harness ended without a result");
    };
    let side = match side {
        "orig" => Side::Orig,
        "rebuild" => Side::Rebuild,
        _ => return reason("the harness ended without a result"),
    };
    Outcome::Crash {
        side,
        input: input.to_owned(),
        detail: stderr,
    }
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use molde_sandbox::Captured;

    use super::*;

    fn output(status: ExecStatus, stdout: &str, stderr: &str) -> ExecOutput {
        ExecOutput {
            status,
            stdout: Captured {
                bytes: stdout.as_bytes().to_vec(),
                truncated: false,
            },
            stderr: Captured {
                bytes: stderr.as_bytes().to_vec(),
                truncated: false,
            },
            elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn seeds_differ_by_pair_and_stay_put() {
        let a = pair_seed(42, "crate::f", "r00");
        assert_eq!(a, pair_seed(42, "crate::f", "r00"));
        assert_ne!(a, pair_seed(42, "crate::f", "r01"));
        assert_ne!(a, pair_seed(43, "crate::f", "r00"));
        assert_ne!(
            pair_seed(0, "crate::fr", "0"),
            pair_seed(0, "crate::f", "r0")
        );
    }

    #[test]
    fn a_dead_harness_is_a_crash_on_the_call_it_was_making() {
        let out = output(
            ExecStatus::Exited(101),
            "",
            "thread has overflowed its stack\nerror: process didn't exit successfully (signal: 6, SIGABRT)",
        );
        assert_eq!(result_line(&out), None);
        match died(&out, "rebuild\n(\"x\",)") {
            Outcome::Crash {
                side,
                input,
                detail,
            } => {
                assert_eq!(side, Side::Rebuild);
                assert_eq!(input, "(\"x\",)");
                assert!(detail.contains("SIGABRT"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(died(&out, ""), Outcome::Aborted { .. }));
        let late = output(ExecStatus::TimedOut, "", "");
        assert_eq!(
            died(&late, "orig\n()"),
            Outcome::Aborted {
                reason: "the pair ran past its time limit".into()
            }
        );
        let printed = output(
            ExecStatus::Exited(0),
            "noise\n{\"cases\":5,\"hung\":0,\"outcome\":\"agree\"}\n",
            "",
        );
        assert_eq!(result_line(&printed).unwrap().cases, 5);
    }
}
