//! Builds the harness in the execution sandbox and runs it pair by pair, as its supervisor
//! (ADR-002, OPEN_QUESTIONS Q7).
//!
//! Each (function, rebuild) pair is a process of its own. It prints each divergence as it finds
//! it, then a summary. A pair that kills its process (a stack overflow, an abort,
//! `process::exit`) does not take the others down, and keeps the divergences it printed: molde
//! reads the progress file the harness writes before each call, and records which call died,
//! on which input. When it was the rebuild's call, that is one more divergence.

use std::path::Path;
use std::time::Duration;

use molde_sandbox::{ExecOutput, ExecStatus, Sandbox};

use crate::DiffError;
use crate::result::{Divergence, DivergenceLine, End, Observation, PairRun, Side, SummaryLine};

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

/// Lints never stop the harness: the copies it builds keep the crate's `#![deny(...)]`, which a
/// newer toolchain or a mutant may trip. The same flags for `build` and `run`, so that `run`
/// does not build again.
const CAP_LINTS: [&str; 2] = ["--config", "build.rustflags=[\"--cap-lints=warn\"]"];

/// Builds the harness in `sandbox`, whose workspace is the harness directory.
pub fn build(sandbox: &mut Sandbox) -> Result<(), DiffError> {
    let out = sandbox.exec(
        &["cargo", "build", "--quiet", CAP_LINTS[0], CAP_LINTS[1]],
        None,
        BUILD_TIMEOUT,
    )?;
    if out.success() {
        Ok(())
    } else {
        Err(DiffError::Build(tail(&out.stderr.text(), 30)))
    }
}

/// Where the compiler put an error, as `--message-format=short` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorAt {
    /// The file, as cargo prints it (relative to the harness, or absolute).
    pub file: String,
    /// From 1.
    pub line: usize,
    /// From 1.
    pub column: usize,
}

/// Like [`build`], but a failed build gives where its errors are, to drop the mutants that do
/// not compile: `Ok(None)` when it built, `Ok(Some((errors, tail)))` when not.
pub fn build_locating(sandbox: &mut Sandbox) -> Result<Option<(Vec<ErrorAt>, String)>, DiffError> {
    let out = sandbox.exec(
        &[
            "cargo",
            "build",
            "--quiet",
            "--message-format=short",
            CAP_LINTS[0],
            CAP_LINTS[1],
        ],
        None,
        BUILD_TIMEOUT,
    )?;
    if out.success() {
        return Ok(None);
    }
    let text = out.stderr.text();
    Ok(Some((errors_at(&text), tail(&text, 30))))
}

/// The errors in short-format compiler output: `file:line:column: error...`.
fn errors_at(text: &str) -> Vec<ErrorAt> {
    text.lines()
        .filter_map(|line| {
            let (place, _) = line.split_once(": error")?;
            let mut parts = place.rsplitn(3, ':');
            let column = parts.next()?.parse().ok()?;
            let line = parts.next()?.parse().ok()?;
            let file = parts.next()?.to_owned();
            Some(ErrorAt { file, line, column })
        })
        .collect()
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
    /// Stop at the first divergence (a mutant is caught once), instead of looking for more.
    pub first_only: bool,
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
        if args.first_only { "1" } else { "8" }.to_owned(),
    ];
    let mut argv = vec!["cargo", "run", "--quiet", CAP_LINTS[0], CAP_LINTS[1], "--"];
    argv.extend(values.iter().map(String::as_str));
    let out = sandbox.exec(&argv, None, pair_limit(args.cases, args.timeout_ms))?;
    let (divergences, summary) = read_output(&out);
    if let Some(summary) = summary {
        return Ok(PairRun {
            cases: summary.cases,
            hung: summary.hung,
            divergences,
            end: summary.end,
        });
    }
    let progress = sandbox
        .read_file(PROGRESS_FILE, 1 << 20)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Ok(died(&out, &progress, divergences))
}

/// The divergences the harness printed, and its summary if it got that far.
fn read_output(out: &ExecOutput) -> (Vec<Divergence>, Option<SummaryLine>) {
    let mut divergences = Vec::new();
    let mut summary = None;
    let text = out.stdout.text();
    // The code under test may print too: lines that do not parse are its.
    for line in text.lines().map(str::trim).filter(|l| l.starts_with('{')) {
        if let Ok(found) = serde_json::from_str::<DivergenceLine>(line) {
            divergences.push(found.divergence);
        } else if let Ok(line) = serde_json::from_str::<SummaryLine>(line) {
            summary = Some(line);
        }
    }
    (divergences, summary)
}

/// What the progress file says about the call that was being made.
struct Progress<'a> {
    side: Side,
    cases: u32,
    hung: u32,
    input: &'a str,
    input_json: &'a str,
    /// Before the rebuild's call: what the original did, as JSON.
    original: &'a str,
}

fn progress(text: &str) -> Option<Progress<'_>> {
    let mut lines = text.splitn(5, '\n');
    let side = match lines.next()? {
        "orig" => Side::Orig,
        "rebuild" => Side::Rebuild,
        _ => return None,
    };
    let (cases, hung) = lines.next()?.split_once(' ')?;
    Some(Progress {
        side,
        cases: cases.parse().ok()?,
        hung: hung.parse().ok()?,
        input: lines.next()?,
        input_json: lines.next()?,
        original: lines.next().unwrap_or(""),
    })
}

/// The run of a pair whose process printed no summary.
fn died(out: &ExecOutput, progress_text: &str, mut divergences: Vec<Divergence>) -> PairRun {
    let stderr = tail(&out.stderr.text(), 5);
    let reason = |what: &str| End::Aborted {
        reason: format!("{what}: {stderr}")
            .trim_end_matches([':', ' '])
            .to_owned(),
    };
    let call = progress(progress_text);
    let end = match (out.status, &call) {
        (ExecStatus::TimedOut, _) => reason("the pair ran past its time limit"),
        (ExecStatus::Expired, _) => reason("the diff's wall-clock budget ran out"),
        (ExecStatus::Exited(_), None) => reason("the harness ended without a result"),
        (ExecStatus::Exited(_), Some(call)) => {
            if call.side == Side::Rebuild {
                divergences.push(Divergence {
                    input: call.input.to_owned(),
                    input_json: serde_json::from_str(call.input_json)
                        .unwrap_or(serde_json::Value::Null),
                    original: serde_json::from_str(call.original)
                        .unwrap_or(Observation::Panic(None)),
                    rebuilt: Observation::Crash(stderr.clone()),
                    shrunk: false,
                });
            }
            End::Crash {
                side: call.side,
                input: call.input.to_owned(),
                detail: stderr.clone(),
            }
        }
    };
    PairRun {
        cases: call.as_ref().map_or(0, |c| c.cases),
        hung: call.as_ref().map_or(0, |c| c.hung),
        divergences,
        end,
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
    fn short_errors_are_located() {
        let text = "\
crates/mutant/src/lib.rs:12:9: error[E0308]: mismatched types
crates/mutant/src/lib.rs:3:1: warning: unused import
/abs/x y/src/a.rs:7:20: error: cannot subtract `&str` from `String`
error: could not compile `mutant` (lib) due to 2 previous errors
";
        assert_eq!(
            errors_at(text),
            [
                ErrorAt {
                    file: "crates/mutant/src/lib.rs".into(),
                    line: 12,
                    column: 9
                },
                ErrorAt {
                    file: "/abs/x y/src/a.rs".into(),
                    line: 7,
                    column: 20
                },
            ]
        );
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
        let found = r#"{"divergence":{"input":"(5,)","input_json":[5],"original":{"value":"5"},"rebuilt":{"value":"6"},"shrunk":true}}"#;
        let out = output(
            ExecStatus::Exited(134),
            &format!("{found}\nnoise from the code under test\n"),
            "thread has overflowed its stack\nfatal runtime error: stack overflow",
        );
        let (divergences, summary) = read_output(&out);
        assert_eq!(divergences.len(), 1);
        assert!(summary.is_none());

        // The rebuild's call killed it: one more divergence, unshrunk.
        let run = died(
            &out,
            "rebuild\n17 1\n(\"x\",)\n[\"x\"]\n{\"value\":\"1\"}",
            divergences.clone(),
        );
        assert_eq!((run.cases, run.hung), (17, 1));
        assert_eq!(run.divergences.len(), 2);
        let last = &run.divergences[1];
        assert_eq!(last.input, "(\"x\",)");
        assert_eq!(last.input_json, serde_json::json!(["x"]));
        assert_eq!(last.original, Observation::Value("1".into()));
        assert!(matches!(&last.rebuilt, Observation::Crash(d) if d.contains("stack overflow")));
        assert!(!last.shrunk);
        assert!(matches!(
            &run.end,
            End::Crash { side: Side::Rebuild, input, .. } if input == "(\"x\",)"
        ));

        // The original's call killed it: the pair ends, with what it had found.
        let run = died(&out, "orig\n3 0\n(1,)\n[1]\n", divergences.clone());
        assert_eq!(run.divergences, divergences);
        assert!(matches!(
            run.end,
            End::Crash {
                side: Side::Orig,
                ..
            }
        ));

        assert!(matches!(
            died(&out, "", Vec::new()).end,
            End::Aborted { .. }
        ));
        let late = output(ExecStatus::TimedOut, "", "");
        assert_eq!(
            died(&late, "orig\n0 0\n()\nnull\n", Vec::new()).end,
            End::Aborted {
                reason: "the pair ran past its time limit".into()
            }
        );
        let printed = output(
            ExecStatus::Exited(0),
            "noise\n{\"cases\":5,\"hung\":0,\"end\":\"completed\"}\n",
            "",
        );
        assert_eq!(read_output(&printed).1.unwrap().cases, 5);
    }
}
