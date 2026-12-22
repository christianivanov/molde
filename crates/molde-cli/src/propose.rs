//! `molde propose`: a regression test for each gap, kept only if it passes the kill-check
//! (SPEC.md §5.6).
//!
//! The tests run in an offline execution sandbox: on the original, where they must pass, then on
//! every successful rebuild, where one that makes the gap must fail. The accepted ones go to
//! `proposals/molde_gaps.rs`; nothing is written in the target crate.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use molde_classify::{
    Binary, GAPS_SCHEMA_VERSION, GapsReport, LineOutcome, crate_lib_name, parse_test_output,
    with_test_file,
};
use molde_core::run::{RebuildId, RunLayout};
use molde_propose::{
    Draft, Names, PROPOSALS_SCHEMA_VERSION, Proposal, ProposalsReport, Ran, TEST_FILE, Verdict,
    drafts, judge, test_file,
};
use molde_sandbox::{ExecOutput, ExecStatus, Sandbox};

use crate::classify::Maker;
use crate::gaps::evaluations;
use crate::harness::{clear, ensure_original, extract_report};
use crate::report::read;
use crate::runs::{load_config, open_run};

/// The longest building the tests may take.
const BUILD_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest running them may take: each makes one call.
const RUN_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest running one of them alone may take.
const ALONE_TIMEOUT: Duration = Duration::from_secs(15);
/// How many times the tests are built again without the ones that do not compile.
const MAX_BUILDS: usize = 5;

pub struct Options {
    pub run: Option<String>,
    pub apply: bool,
}

pub fn propose(options: &Options) -> anyhow::Result<()> {
    if options.apply {
        bail!("--apply is not implemented yet (task T5.3)");
    }
    let (_, root) = load_config()?;
    let (layout, manifest) = open_run(&root, options.run.as_deref())?;
    let gaps: Option<GapsReport> = read(&layout.gaps(), GAPS_SCHEMA_VERSION, "molde classify")?;
    let Some(gaps) = gaps else {
        bail!(
            "run {} has no gaps yet; run `molde diff`, then `molde classify`",
            manifest.run_id
        );
    };
    let extract = extract_report(&layout)?;
    discard(&layout)?;
    let drafts = drafts(&gaps, &evaluations(&layout)?, &extract);
    let mut verdicts: Vec<Option<Verdict>> = drafts
        .iter()
        .map(|d| {
            let reason = d.test.as_ref().err()?.clone();
            Some(Verdict::Rejected { reason })
        })
        .collect();

    let mut original_code = vec![None; drafts.len()];
    let mut start = String::new();
    if verdicts.iter().any(Option::is_none) {
        ensure_original(&layout, &manifest)?;
        let maker = Maker::new(manifest.config.sandbox.backend, &layout)?;
        let work = layout.proposals().join("check");

        // On the original. A test that does not compile there is dropped: it uses something that
        // cannot be compared or named from outside the crate.
        let original = layout.original();
        let lib = crate_lib_name(&original)?;
        let names = Names {
            lib: &lib,
            renames: None,
        };
        for (slot, draft) in original_code.iter_mut().zip(&drafts) {
            *slot = draft.test.as_ref().ok().map(|t| t.code(&names));
        }
        let tests = pick(&drafts, &verdicts, &original_code);
        let on_original;
        (on_original, start) = check(&maker, &original, &work.join("orig"), &tests)
            .context("cannot run the proposed tests on the original")?;
        for (test, ran) in tests.iter().zip(&on_original) {
            if let Outcome::DoesNotCompile(error) = ran {
                verdicts[test.index] = Some(Verdict::Rejected {
                    reason: format!("it does not compile: {error}"),
                });
            } else if ran.ran() != Ran::Passed {
                verdicts[test.index] = Some(judge(ran.ran(), &[], &[]));
            }
        }

        // On every rebuild, with its names.
        let mut on_rebuilds: Vec<Vec<(String, Ran)>> = vec![Vec::new(); drafts.len()];
        if verdicts.iter().any(Option::is_none) {
            let rebuilds: Vec<RebuildId> = manifest.successful_rebuilds().map(|r| r.id).collect();
            for id in rebuilds {
                let dir = layout.rebuild(id);
                let lib = crate_lib_name(&dir)?;
                let names = Names {
                    lib: &lib,
                    renames: extract.renames.as_ref(),
                };
                let code: Vec<Option<String>> = drafts
                    .iter()
                    .map(|d| d.test.as_ref().ok().map(|t| t.code(&names)))
                    .collect();
                let tests = pick(&drafts, &verdicts, &code);
                let (results, _) = check(&maker, &dir, &work.join(id.to_string()), &tests)
                    .with_context(|| format!("cannot run the proposed tests on rebuild {id}"))?;
                for (test, outcome) in tests.iter().zip(results) {
                    let id = id.to_string();
                    let ran = match outcome.ran() {
                        // Slow, not stuck: `molde diff` saw it end.
                        Ran::Hung if !drafts[test.index].hang.contains(&id) => Ran::Unknown,
                        ran => ran,
                    };
                    on_rebuilds[test.index].push((id, ran));
                }
            }
        }
        for (i, draft) in drafts.iter().enumerate() {
            verdicts[i]
                .get_or_insert_with(|| judge(Ran::Passed, &on_rebuilds[i], &draft.divergent));
        }
    }

    let proposals: Vec<Proposal> = drafts
        .into_iter()
        .zip(verdicts)
        .zip(original_code)
        .filter_map(|((draft, verdict), test)| {
            Some(Proposal {
                gap: draft.gap,
                kind: draft.kind,
                function: draft.function,
                name: draft.name,
                test,
                verdict: verdict?,
            })
        })
        .collect();
    write(
        &layout,
        &ProposalsReport {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            proposals,
        },
        &start,
    )
}

/// Removes the run's proposals, and the report that may show them.
pub fn discard(layout: &RunLayout) -> anyhow::Result<()> {
    clear(&layout.proposals())?;
    crate::report::discard(layout)
}

/// Writes and prints the proposals. `start` is what the test file starts with.
fn write(layout: &RunLayout, report: &ProposalsReport, start: &str) -> anyhow::Result<()> {
    let dir = layout.proposals();
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let save = |path: &Path, text: &str| {
        std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
    };
    save(
        &layout.proposals_json(),
        &(serde_json::to_string_pretty(report)? + "\n"),
    )?;
    let mut accepted = Vec::new();
    for proposal in &report.proposals {
        let head = format!(
            "{} {} in {}",
            proposal.gap, proposal.kind, proposal.function
        );
        match (&proposal.verdict, &proposal.test) {
            (Verdict::Accepted { kills }, Some(test)) => {
                println!("{head}: accepted, it fails on {}\n", kills.join(", "));
                for line in test.lines() {
                    println!("    {line}");
                }
                println!();
                accepted.push(test.clone());
            }
            (Verdict::Accepted { .. }, None) => {}
            (Verdict::Rejected { reason }, _) => println!("{head}: no test: {reason}"),
        }
    }
    let summary = if report.proposals.is_empty() {
        "no gaps, so there is nothing to propose".to_owned()
    } else {
        format!(
            "accepted a test for {} of {} gaps",
            report.accepted(),
            report.proposals.len()
        )
    };
    if accepted.is_empty() {
        println!("{summary}");
        return Ok(());
    }
    let file = dir.join("molde_gaps.rs");
    save(&file, &(start.to_owned() + &test_file(&accepted).text))?;
    println!(
        "{summary}\nto keep them, copy {} to {TEST_FILE}",
        file.display()
    );
    Ok(())
}

/// A test to run on a crate.
struct ToRun<'a> {
    /// Its place among the drafts.
    index: usize,
    name: &'a str,
    code: &'a str,
}

/// The tests without a verdict yet.
fn pick<'a>(
    drafts: &'a [Draft],
    verdicts: &[Option<Verdict>],
    code: &'a [Option<String>],
) -> Vec<ToRun<'a>> {
    drafts
        .iter()
        .zip(verdicts)
        .zip(code)
        .enumerate()
        .filter_map(|(index, ((draft, verdict), code))| {
            (verdict.is_none()).then_some(ToRun {
                index,
                name: &draft.name,
                code: code.as_deref()?,
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Ran(Ran),
    DoesNotCompile(String),
}

impl Outcome {
    fn ran(&self) -> Ran {
        match self {
            Outcome::Ran(ran) => *ran,
            Outcome::DoesNotCompile(_) => Ran::Unknown,
        }
    }
}

/// Runs `tests` on a copy, in `work`, of the crate in `krate`. Also returns what the test file
/// must start with there.
fn check(
    maker: &Maker,
    krate: &Path,
    work: &Path,
    tests: &[ToRun<'_>],
) -> anyhow::Result<(Vec<Outcome>, String)> {
    let mut outcomes: Vec<Option<Outcome>> = vec![None; tests.len()];
    let file = Path::new(TEST_FILE);
    let code = |outcomes: &[Option<Outcome>]| {
        let left: Vec<usize> = (0..tests.len())
            .filter(|i| outcomes[*i].is_none())
            .collect();
        let code: Vec<String> = left.iter().map(|i| tests[*i].code.to_owned()).collect();
        (left, test_file(&code))
    };
    let (mut left, mut text) = code(&outcomes);
    let start = with_test_file(krate, file, &text.text, work)?;
    let mut sandbox = maker.sandbox(work)?;
    for round in 1.. {
        let build = sandbox.exec(
            &[
                "cargo",
                "test",
                "--no-run",
                "--quiet",
                "--test",
                "molde_gaps",
                "--message-format=short",
            ],
            None,
            BUILD_TIMEOUT,
        )?;
        if build.success() {
            break;
        }
        let stderr = build.stderr.text();
        let mut found = false;
        for (line, error) in errors_in(&stderr, TEST_FILE) {
            let line = line.saturating_sub(start.lines().count());
            let at = text.lines.iter().position(|lines| lines.contains(&line));
            if let Some(test) = at.map(|at| left[at]) {
                outcomes[test].get_or_insert(Outcome::DoesNotCompile(error));
                found = true;
            }
        }
        if !found || round == MAX_BUILDS {
            let errors: Vec<&str> = stderr.lines().filter(|l| l.contains("error")).collect();
            bail!("the tests do not build:\n{}", errors.join("\n"));
        }
        (left, text) = code(&outcomes);
        if left.is_empty() {
            break;
        }
        sandbox.write_file(TEST_FILE, (start.clone() + &text.text).as_bytes())?;
    }

    if !left.is_empty() {
        let all = run_tests(&mut sandbox, None)?;
        for i in left {
            // A test that hangs or kills the process hides the others: they run alone.
            let ran = match result(&all, tests[i].name) {
                Some(ran) => ran,
                None => {
                    let alone = run_tests(&mut sandbox, Some(tests[i].name))?;
                    result(&alone, tests[i].name).unwrap_or(match alone.status {
                        ExecStatus::TimedOut => Ran::Hung,
                        ExecStatus::Exited(code) if code != 0 => Ran::Failed,
                        _ => Ran::Unknown,
                    })
                }
            };
            outcomes[i] = Some(Outcome::Ran(ran));
        }
    }
    let outcomes = outcomes
        .into_iter()
        .map(|o| o.unwrap_or(Outcome::Ran(Ran::Unknown)))
        .collect();
    Ok((outcomes, start))
}

/// Runs the test file, or only the test `name` of it.
fn run_tests(sandbox: &mut Sandbox, name: Option<&str>) -> anyhow::Result<ExecOutput> {
    let only = name.map_or(String::new(), |n| format!(" -- --exact {n}"));
    let timeout = name.map_or(RUN_TIMEOUT, |_| ALONE_TIMEOUT);
    // Stderr into stdout: the results after the `Running` line of their binary.
    let command = format!("cargo test --test molde_gaps{only} 2>&1");
    Ok(sandbox.exec(&["sh", "-c", &command], None, timeout)?)
}

/// How the test `name` went, if `output` says.
fn result(output: &ExecOutput, name: &str) -> Option<Ran> {
    let lines = parse_test_output(&output.stdout.text());
    let line = lines
        .iter()
        .find(|l| l.name == name && l.binary == Binary::Test(TEST_FILE.into()))?;
    match line.outcome {
        LineOutcome::Ok => Some(Ran::Passed),
        LineOutcome::Failed => Some(Ran::Failed),
        LineOutcome::Ignored => None,
    }
}

/// The errors in `file` in short-format compiler output (`file:line:column: error[E]: text`),
/// with their lines.
fn errors_in(output: &str, file: &str) -> Vec<(usize, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (place, error) = line.split_once(": error")?;
            let mut parts = place.rsplitn(3, ':');
            let _column = parts.next()?;
            let at = parts.next()?.parse().ok()?;
            let (_, text) = error.split_once(": ")?;
            parts
                .next()?
                .replace('\\', "/")
                .ends_with(file)
                .then(|| (at, text.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_errors_are_located() {
        let output = "\
src/lib.rs:1:1: warning: unused
tests/molde_gaps.rs:7:5: error[E0369]: binary operation `==` cannot be applied to type `demo::T`
src/lib.rs:9:5: error: something else
error: could not compile `demo` (test \"molde_gaps\") due to 1 previous error
";
        assert_eq!(
            errors_in(output, TEST_FILE),
            [(
                7,
                "binary operation `==` cannot be applied to type `demo::T`".to_owned()
            )]
        );
    }
}
