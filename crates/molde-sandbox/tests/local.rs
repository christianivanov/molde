//! The local backend (`backend = "none"`): no isolation, but the same interface, timeouts and
//! copies as a container.

#![allow(clippy::unwrap_used)]
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use molde_sandbox::{ExecStatus, Limits, Sandbox, SandboxError};

const MINUTE: Duration = Duration::from_secs(60);

fn crate_dir(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn one() -> u8 { 1 }\n#[test] fn works() { assert_eq!(one(), 1); }\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("target/debug")).unwrap();
    fs::write(dir.join("target/debug/stale"), "").unwrap();
}

fn sandbox(wall: Duration) -> (tempfile::TempDir, Sandbox) {
    let dir = tempfile::tempdir().unwrap();
    crate_dir(dir.path());
    let sandbox = Sandbox::local(dir.path(), Limits::default(), wall).unwrap();
    (dir, sandbox)
}

#[test]
fn commands_run_in_a_copy_with_a_reduced_environment() {
    let (original, mut sandbox) = sandbox(10 * MINUTE);
    assert!(!sandbox.isolated());
    let ls = sandbox.exec(&["ls", "-A"], None, MINUTE).unwrap();
    assert_eq!(ls.stdout.text(), "Cargo.toml\nsrc\n");

    let env = sandbox.exec(&["env"], None, MINUTE).unwrap().stdout.text();
    let keys: Vec<_> = env.lines().filter_map(|l| l.split('=').next()).collect();
    for key in &keys {
        assert!(
            [
                "PATH",
                "HOME",
                "CARGO_HOME",
                "RUSTUP_HOME",
                "RUSTUP_TOOLCHAIN",
                "TMPDIR",
                "LANG",
                "CARGO_TARGET_DIR",
                "CARGO_NET_OFFLINE",
                "PWD",
            ]
            .contains(key),
            "unexpected {key}"
        );
    }

    let test = sandbox
        .exec(&["cargo", "test", "-q"], None, 5 * MINUTE)
        .unwrap();
    assert!(test.success(), "{}", test.stderr.text());
    // The build output goes elsewhere, and the original is untouched.
    sandbox.write_file("src/new.rs", b"// new\n").unwrap();
    assert!(!original.path().join("src/new.rs").exists());
    let out = tempfile::tempdir().unwrap();
    let exported = sandbox.export(out.path()).unwrap();
    let mut files: Vec<_> = exported
        .files
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    files.sort();
    assert_eq!(
        files,
        ["Cargo.lock", "Cargo.toml", "src/lib.rs", "src/new.rs"]
    );

    let missing = sandbox.exec(&["no-such-program"], None, MINUTE).unwrap();
    assert_eq!(missing.status, ExecStatus::Exited(127));
    assert!(matches!(
        sandbox.exec(&[], None, MINUTE),
        Err(SandboxError::EmptyCommand)
    ));
}

#[test]
fn timeouts_kill_the_command_and_what_it_started() {
    let (_dir, mut sandbox) = sandbox(10 * MINUTE);
    let start = Instant::now();
    let hang = sandbox
        .exec(
            &["sh", "-c", "sleep 600 & sleep 600"],
            None,
            Duration::from_millis(500),
        )
        .unwrap();
    assert_eq!(hang.status, ExecStatus::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(10));

    // A background process with the output redirected would not hold the command up, and it
    // does not outlive it either.
    let marker = sandbox.id() + "/alive";
    let script = format!("(sleep 2; touch {marker}) > /dev/null 2>&1 &");
    assert!(
        sandbox
            .exec(&["sh", "-c", &script], None, MINUTE)
            .unwrap()
            .success()
    );
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        !Path::new(&marker).exists(),
        "the background process survived"
    );
}

#[test]
fn the_wall_clock_budget_ends_the_sandbox() {
    let (_dir, mut sandbox) = sandbox(Duration::from_secs(1));
    let long = sandbox.exec(&["sleep", "600"], None, MINUTE).unwrap();
    assert_eq!(long.status, ExecStatus::Expired);
    let next = sandbox.exec(&["true"], None, MINUTE).unwrap();
    assert_eq!(next.status, ExecStatus::Expired);
    assert_eq!(
        sandbox.read_file("Cargo.toml", 1 << 10).unwrap()[..9],
        *b"[package]"
    );
}

#[test]
fn files_are_read_and_written_inside_the_workspace_only() {
    let (_dir, mut sandbox) = sandbox(10 * MINUTE);
    sandbox.write_file("a/b/c.txt", b"deep").unwrap();
    assert_eq!(sandbox.read_file("a/b/c.txt", 10).unwrap(), b"deep");
    assert!(matches!(
        sandbox.read_file("a/b/c.txt", 2),
        Err(SandboxError::TooLarge { .. })
    ));
    assert!(matches!(
        sandbox.read_file("../x", 10),
        Err(SandboxError::BadPath(_))
    ));
    assert!(matches!(
        sandbox.write_file("/etc/x", b""),
        Err(SandboxError::BadPath(_))
    ));

    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), "s").unwrap();
    let link = format!(
        "ln -s {} escape && ln -s {}/secret file",
        outside.path().display(),
        outside.path().display()
    );
    assert!(
        sandbox
            .exec(&["sh", "-c", &link], None, MINUTE)
            .unwrap()
            .success()
    );
    assert!(matches!(
        sandbox.read_file("escape/secret", 10),
        Err(SandboxError::BadPath(_))
    ));
    assert!(matches!(
        sandbox.write_file("escape/new", b"x"),
        Err(SandboxError::BadPath(_))
    ));
    assert!(matches!(
        sandbox.read_file("file", 10),
        Err(SandboxError::NotAFile(_))
    ));
    assert!(matches!(
        sandbox.write_file("file", b"x"),
        Err(SandboxError::NotAFile(_))
    ));
    assert!(!outside.path().join("new").exists());
    assert_eq!(
        fs::read_to_string(outside.path().join("secret")).unwrap(),
        "s"
    );
}
