//! The `molde` command-line interface (SPEC.md §10).
//!
//! Exit codes (SPEC.md §10):
//! - `0`: ok
//! - `1`: the tightness threshold (`--fail-under`) was not met
//! - `2`: usage or configuration error
//! - `3`: calibration failed, results are untrusted

mod calibrate;
mod classify;
mod diff;
mod extract;
mod gaps;
mod harness;
mod propose;
mod rebuild;
mod report;
mod runs;

use std::path::Path;
use std::process::{Command as Process, ExitCode};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand, ValueEnum};
use molde_core::config::{CONFIG_FILE_NAME, Config};

/// Exit code for usage or configuration errors. Clap uses the same code for bad arguments.
const EXIT_USAGE: u8 = 2;
/// Exit code when the calibration failed: the results cannot be trusted.
const EXIT_UNCALIBRATED: u8 = 3;

/// Measure how tightly your tests pin down your code's behavior.
#[derive(Debug, Parser)]
#[command(name = "molde", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Write molde.toml with defaults and check docker and the toolchain
    Init {
        /// Overwrite an existing molde.toml
        #[arg(long)]
        force: bool,
    },
    /// Build the blank crate and the hidden test split
    Extract,
    /// Run the contamination probe
    Probe,
    /// Run the agents in sandboxes
    Rebuild {
        /// Number of rebuilds
        #[arg(short = 'n', long)]
        n: Option<u32>,
        /// The run to rebuild, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
        /// Let agents other than the mock run with sandbox backend "none"
        #[arg(long)]
        allow_unsandboxed: bool,
    },
    /// Run the identity and sensitivity checks
    Calibrate {
        /// The run to calibrate, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
    },
    /// Run the differential harness
    Diff {
        /// The run to compare, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
    },
    /// Find the rebuilds that overfit, and cluster the divergences into classified gaps
    Classify {
        /// The run to classify, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
    },
    /// Propose tests that close the gaps, checked against the original and the rebuilds
    Propose {
        /// The run to propose for, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
        /// Write the accepted tests into the target as a patch
        #[arg(long)]
        apply: bool,
    },
    /// Compute the metrics, write report.json and report.md, and print a summary
    Report {
        /// The run to report, such as 2026-12-13T01-50-00Z (default: the latest)
        #[arg(long)]
        run: Option<String>,
        /// Print the report in this format instead of the summary
        #[arg(long, value_enum)]
        format: Option<ReportFormat>,
    },
    /// Run the whole pipeline
    Run {
        /// Apply the proposals and re-run once
        #[arg(long = "loop")]
        closed_loop: bool,
        /// Exit with code 1 if the crate tightness is below this value
        #[arg(long, value_name = "TIGHTNESS")]
        fail_under: Option<f64>,
    },
    /// Show estimated vs actual cost of a run
    Cost,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReportFormat {
    Md,
    Json,
}

impl Command {
    /// The SPEC.md §12 task that implements this command, if one is scheduled.
    fn task(&self) -> Option<&'static str> {
        match self {
            Command::Extract
            | Command::Rebuild { .. }
            | Command::Init { .. }
            | Command::Diff { .. }
            | Command::Calibrate { .. }
            | Command::Classify { .. }
            | Command::Propose { .. }
            | Command::Report { .. } => None,
            Command::Run { .. } => Some("T5.3"),
            Command::Probe => Some("T6.1"),
            Command::Cost => None,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Init { force } => init(force),
        Command::Extract => extract::extract(),
        Command::Rebuild {
            n,
            run,
            allow_unsandboxed,
        } => rebuild::rebuild(&rebuild::Options {
            n,
            run,
            allow_unsandboxed,
        }),
        Command::Diff { run } => diff::diff(&diff::Options { run }),
        Command::Classify { run } => classify::classify(&classify::Options { run }),
        Command::Propose { run, apply } => propose::propose(&propose::Options { run, apply }),
        Command::Report { run, format } => report::report(&report::Options { run, format }),
        Command::Calibrate { run } => match calibrate::calibrate(&calibrate::Options { run }) {
            Ok(true) => Ok(()),
            Ok(false) => return ExitCode::from(EXIT_UNCALIBRATED),
            Err(err) => Err(err),
        },
        other => {
            let task = other
                .task()
                .map_or_else(|| "not scheduled yet".to_owned(), |t| format!("task {t}"));
            Err(anyhow::anyhow!(
                "this command is not implemented yet ({task})"
            ))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("molde: {err:#}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// `molde init`: write the default molde.toml in the current directory, then check the tools.
fn init(force: bool) -> anyhow::Result<()> {
    let path = Path::new(CONFIG_FILE_NAME);
    if path.exists() && !force {
        bail!("{CONFIG_FILE_NAME} already exists (use --force to overwrite it)");
    }
    std::fs::write(path, Config::default_toml())
        .with_context(|| format!("cannot write {CONFIG_FILE_NAME}"))?;
    println!("wrote {CONFIG_FILE_NAME}");

    for (tool, args, hint) in [
        ("cargo", &["--version"][..], "molde needs a Rust toolchain"),
        (
            "docker",
            &["version", "--format", "{{.Server.Version}}"][..],
            "the default sandbox needs a running Docker daemon; \
             set [sandbox] backend in molde.toml to use another one",
        ),
    ] {
        match tool_version(tool, args) {
            Some(version) => println!("found {tool} {version}"),
            None => eprintln!("warning: {tool} is not available: {hint}"),
        }
    }
    Ok(())
}

/// The first line a tool prints for `args`, or `None` if it is missing or fails.
fn tool_version(tool: &str, args: &[&str]) -> Option<String> {
    let output = Process::new(tool).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next()?.trim();
    let version = line.strip_prefix(&format!("{tool} ")).unwrap_or(line);
    Some(version.to_owned())
}
