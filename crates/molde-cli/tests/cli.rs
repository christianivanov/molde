// Test helpers may panic: SPEC §15 only bans unwrap()/expect() in library code.
#![allow(clippy::expect_used)]

use std::process::{Command, Output};

fn molde(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_molde"))
        .args(args)
        .output()
        .expect("failed to run the molde binary")
}

#[test]
fn version_prints_name_and_version() {
    let out = molde(&["--version"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.trim(),
        format!("molde {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_lists_every_spec_command() {
    let out = molde(&["--help"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for cmd in [
        "init",
        "extract",
        "probe",
        "rebuild",
        "calibrate",
        "diff",
        "classify",
        "propose",
        "report",
        "run",
        "cost",
    ] {
        let listed = stdout
            .lines()
            .any(|l| l.split_whitespace().next() == Some(cmd));
        assert!(listed, "`{cmd}` missing from --help:\n{stdout}");
    }
}

#[test]
fn missing_subcommand_is_a_usage_error() {
    assert_eq!(molde(&[]).status.code(), Some(2));
}

#[test]
fn unimplemented_command_exits_with_usage_code() {
    let out = molde(&["diff"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not implemented yet"));
}
