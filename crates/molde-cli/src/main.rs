//! The `molde` command-line interface (SPEC.md §10).
//!
//! Exit codes (SPEC.md §10):
//! - `0`: ok
//! - `1`: the tightness threshold (`--fail-under`) was not met
//! - `2`: usage or configuration error
//! - `3`: calibration failed, results are untrusted

use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

/// Exit code for usage or configuration errors. Clap uses the same code for bad arguments.
const EXIT_USAGE: u8 = 2;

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
    Init,
    /// Build the blank crate and the hidden test split
    Extract,
    /// Run the contamination probe
    Probe,
    /// Run the agents in sandboxes
    Rebuild {
        /// Number of rebuilds
        #[arg(short = 'n', long)]
        n: Option<u32>,
    },
    /// Run the identity and sensitivity checks
    Calibrate,
    /// Run the differential harness
    Diff,
    /// Classify divergences into gaps
    Classify,
    /// Propose tests that close the gaps
    Propose {
        /// Write the accepted tests into the target as a patch
        #[arg(long)]
        apply: bool,
    },
    /// Render the report
    Report {
        /// Output format
        #[arg(long, value_enum, default_value_t = ReportFormat::Md)]
        format: ReportFormat,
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
            Command::Extract => Some("M1"),
            Command::Rebuild { .. } => Some("T2.2"),
            Command::Calibrate => Some("T3.5"),
            Command::Diff => Some("T3.1"),
            Command::Classify => Some("T4.2"),
            Command::Report { .. } => Some("T4.3"),
            Command::Propose { .. } => Some("T5.1"),
            Command::Run { .. } => Some("T5.3"),
            Command::Probe => Some("T6.1"),
            Command::Init | Command::Cost => None,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let task = cli
        .command
        .task()
        .map_or_else(|| "not scheduled yet".to_owned(), |t| format!("task {t}"));
    eprintln!("molde: this command is not implemented yet ({task}).");
    ExitCode::from(EXIT_USAGE)
}
