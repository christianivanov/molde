//! The sandbox's guarantees (ADR-003, "Consequences"), checked against a real Docker daemon.
//!
//! These tests need a running daemon and pull the `rust` image once, so they are ignored by
//! default. Run them with `cargo test -p molde-sandbox -- --ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use molde_extract::{BlankOptions, FnFilter, HIDDEN_MANIFEST, HiddenManifest, blank_crate};
use molde_sandbox::{
    Docker, EgressProxy, ExecOutput, ExecStatus, Limits, Network, PROXY_HOST, PROXY_PORT, Sandbox,
    SandboxError, SandboxImage, SandboxSpec, VendorVolume, host_rust_version, vendor_dependencies,
};

fn docker() -> Docker {
    let docker = Docker::new();
    docker.check().expect("a running Docker daemon");
    docker
}

fn image() -> &'static SandboxImage {
    static IMAGE: OnceLock<SandboxImage> = OnceLock::new();
    IMAGE.get_or_init(|| SandboxImage::ensure(&docker(), &host_rust_version().unwrap()).unwrap())
}

fn spec(wall: Duration) -> SandboxSpec<'static> {
    SandboxSpec {
        image: image(),
        vendor: None,
        network: Network::None,
        limits: Limits {
            memory_bytes: 1 << 30,
            pids: 256,
            ..Limits::default()
        },
        wall,
    }
}

const MINUTE: Duration = Duration::from_secs(60);

fn sh(sandbox: &mut Sandbox, script: &str) -> ExecOutput {
    sandbox.exec(&["sh", "-c", script], None, MINUTE).unwrap()
}

fn stdout(sandbox: &mut Sandbox, script: &str) -> String {
    let out = sh(sandbox, script);
    assert!(out.success(), "{script}: {out:?}");
    out.stdout.text()
}

fn write_crate(dir: &Path, deps: &str, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}"
        ),
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

#[test]
#[ignore = "needs a Docker daemon"]
fn sandboxes_run_unprivileged_offline_and_without_host_environment() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "pub fn f() -> u8 { 1 }\n");
    let mut sandbox = Sandbox::docker(&docker(), &spec(10 * MINUTE), dir.path()).unwrap();

    assert_eq!(stdout(&mut sandbox, "id -u").trim(), "1000");
    let caps = stdout(&mut sandbox, "grep Cap /proc/self/status");
    for line in caps.lines() {
        assert!(line.ends_with("0000000000000000"), "{line}");
    }
    assert!(
        !sh(&mut sandbox, "touch /etc/x").success(),
        "the root filesystem is read-only"
    );
    assert!(
        !sh(&mut sandbox, "touch /usr/local/cargo/x").success(),
        "the toolchain is read-only"
    );

    // No network: only the loopback interface, no name resolution, no route out.
    assert_eq!(stdout(&mut sandbox, "ls /sys/class/net").trim(), "lo");
    assert!(!sh(&mut sandbox, "getent hosts crates.io").success());
    let tcp = sandbox
        .exec(&["bash", "-c", "echo > /dev/tcp/1.1.1.1/443"], None, MINUTE)
        .unwrap();
    assert!(!tcp.success(), "{tcp:?}");

    // No host environment: only what the image sets.
    let env = sandbox.exec(&["env"], None, MINUTE).unwrap().stdout.text();
    let keys: Vec<_> = env.lines().filter_map(|l| l.split('=').next()).collect();
    let allowed = [
        "PATH",
        "HOSTNAME",
        "HOME",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "RUST_VERSION",
        "CARGO_TARGET_DIR",
        "CARGO_NET_OFFLINE",
    ];
    for key in &keys {
        assert!(allowed.contains(key), "unexpected variable {key} in\n{env}");
    }
    if let Ok(home) = std::env::var("HOME") {
        assert!(!env.contains(&home), "the host's HOME leaked:\n{env}");
    }

    // The crate builds and its tests run.
    let build = sandbox.exec(&["cargo", "test"], None, 5 * MINUTE).unwrap();
    assert!(build.success(), "{}", build.stderr.text());
}

/// Lines of `original` that appear nowhere under `blank`: what blanking removed.
fn removed_lines(original: &Path, blank: &Path) -> Vec<String> {
    let mut kept = String::new();
    for file in rust_files(blank) {
        kept.push_str(&fs::read_to_string(file).unwrap());
    }
    let text = fs::read_to_string(original).unwrap();
    text.lines()
        .map(str::trim)
        .filter(|l| l.len() > 20 && !l.starts_with("//") && !kept.contains(*l))
        .map(str::to_owned)
        .collect()
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

#[test]
#[ignore = "needs a Docker daemon"]
fn hidden_tests_and_the_original_source_never_enter_a_sandbox() {
    let run = tempfile::tempdir().unwrap();
    let blank = run.path().join("blank");
    let hidden = run.path().join("hidden_tests");
    let options = BlankOptions {
        filter: FnFilter::all(),
        blindness: molde_core::config::Blindness::L0,
        hidden_ratio: 0.5,
        seed: 7,
        obfuscate: false,
    };
    blank_crate(&fixture("dur"), &blank, &hidden, &options).unwrap();
    fs::write(hidden.join("SENTINEL"), "molde-sentinel-hidden-3f9a").unwrap();

    // Markers: the names of the hidden tests and lines of the original bodies.
    let manifest: HiddenManifest =
        serde_json::from_str(&fs::read_to_string(hidden.join(HIDDEN_MANIFEST)).unwrap()).unwrap();
    let mut markers: Vec<String> = manifest
        .tests
        .iter()
        .filter_map(|t| {
            let rest = t.source.split("fn ").nth(1)?;
            Some(format!("fn {}(", rest.split('(').next()?.trim()))
        })
        .collect();
    let removed = removed_lines(&fixture("dur").join("src/lib.rs"), &blank);
    assert!(!removed.is_empty());
    markers.extend(removed);
    let blank_text: String = rust_files(&blank)
        .iter()
        .map(|f| fs::read_to_string(f).unwrap())
        .collect();
    // A hidden test may share its name with a visible one in another module.
    markers.retain(|m| !blank_text.contains(m.as_str()));
    assert!(markers.len() > 3, "{markers:?}");
    markers.push("molde-sentinel-hidden-3f9a".into());

    let mut sandbox = Sandbox::docker(&docker(), &spec(10 * MINUTE), &blank).unwrap();
    assert!(sh(&mut sandbox, "test -f /work/Cargo.toml").success());
    let mut grep = vec![
        "grep",
        "-rFls",
        "--exclude-dir=proc",
        "--exclude-dir=sys",
        "--exclude-dir=dev",
    ];
    // The same search finds what is there: the blank crate and the system's own files.
    let mut control = grep.clone();
    control.extend(["-e", "pub fn parse_duration(", "-e", "PRETTY_NAME=", "/"]);
    let seen = sandbox
        .exec(&control, None, 10 * MINUTE)
        .unwrap()
        .stdout
        .text();
    assert!(seen.contains("/work/src/lib.rs"), "{seen}");
    assert!(seen.contains("/usr/lib/os-release"), "{seen}");

    for marker in &markers {
        grep.extend(["-e", marker.as_str()]);
    }
    grep.push("/");
    let found = sandbox.exec(&grep, None, 10 * MINUTE).unwrap();
    // 1: nothing found; 2: also some unreadable files (the errors are silenced).
    assert!(
        matches!(found.status, ExecStatus::Exited(1 | 2)),
        "{found:?}"
    );
    assert_eq!(found.stdout.text(), "", "markers found in the sandbox");

    // The visible tests compile against the blank crate, offline.
    let build = sandbox
        .exec(&["cargo", "test", "--no-run"], None, 5 * MINUTE)
        .unwrap();
    assert!(build.success(), "{}", build.stderr.text());
}

#[test]
#[ignore = "needs a Docker daemon"]
fn vendored_dependencies_build_offline_and_nothing_else_does() {
    let docker = docker();
    let dir = tempfile::tempdir().unwrap();
    let krate = dir.path().join("blank");
    write_crate(
        &krate,
        "itoa = \"1\"\n",
        "pub fn show(x: u32) -> String { itoa::Buffer::new().format(x).to_owned() }\n\
         #[test] fn shows() { assert_eq!(show(42), \"42\"); }\n",
    );
    let deps = vendor_dependencies(&krate, &dir.path().join("vendor")).unwrap();
    assert!(krate.join("Cargo.lock").is_file());
    let volume = VendorVolume::create(&docker, image(), &deps).unwrap();
    let spec = SandboxSpec {
        vendor: Some(&volume),
        ..spec(10 * MINUTE)
    };
    let mut sandbox = Sandbox::docker(&docker, &spec, &krate).unwrap();

    let test = sandbox.exec(&["cargo", "test"], None, 5 * MINUTE).unwrap();
    assert!(test.success(), "{}", test.stderr.text());
    assert!(test.stdout.text().contains("test shows ... ok"));
    assert!(
        !sh(&mut sandbox, "touch /vendor/x").success(),
        "the vendor volume is read-only"
    );

    // A dependency that was not vendored cannot be fetched.
    let manifest = sandbox.read_file("Cargo.toml", 1 << 16).unwrap();
    let manifest = String::from_utf8(manifest).unwrap() + "ryu = \"1\"\n";
    sandbox
        .write_file("Cargo.toml", manifest.as_bytes())
        .unwrap();
    let fetch = sandbox.exec(&["cargo", "build"], None, 5 * MINUTE).unwrap();
    assert!(!fetch.success());
    assert!(
        fetch.stderr.text().contains("ryu"),
        "{}",
        fetch.stderr.text()
    );
}

#[test]
#[ignore = "needs a Docker daemon"]
fn runaway_commands_are_contained() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "");
    let mut sandbox = Sandbox::docker(&docker(), &spec(10 * MINUTE), dir.path()).unwrap();
    sandbox.write_file("notes.txt", b"kept").unwrap();
    assert!(sh(&mut sandbox, "echo gone > /tmp/scratch").success());
    let baseline: u32 = stdout(&mut sandbox, "cat /sys/fs/cgroup/pids.current")
        .trim()
        .parse()
        .unwrap();

    // A hang is killed at its timeout.
    let start = Instant::now();
    let hang = sandbox
        .exec(&["sleep", "600"], None, Duration::from_secs(2))
        .unwrap();
    assert_eq!(hang.status, ExecStatus::TimedOut);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );

    // A fork bomb hits the process limit, and nothing it started survives the command.
    let bomb = sandbox
        .exec(
            &["bash", "-c", ":(){ :|:& };:; sleep 3"],
            None,
            Duration::from_secs(20),
        )
        .unwrap();
    assert_ne!(bomb.status, ExecStatus::Expired);
    let after: u32 = stdout(&mut sandbox, "cat /sys/fs/cgroup/pids.current")
        .trim()
        .parse()
        .unwrap();
    assert_eq!(after, baseline, "processes left over");

    // So does a process that leaves its session.
    assert!(sh(&mut sandbox, "setsid sleep 600 > /dev/null 2>&1 &").success());
    let after: u32 = stdout(&mut sandbox, "cat /sys/fs/cgroup/pids.current")
        .trim()
        .parse()
        .unwrap();
    assert_eq!(after, baseline, "a detached process survived");

    // A memory hog is killed; the sandbox goes on.
    let hog = sh(
        &mut sandbox,
        "head -c 3000000000 /dev/zero | tail > /dev/null",
    );
    assert_eq!(hog.status, ExecStatus::Exited(137), "{hog:?}");

    // The workspace survives all of it; /tmp does not.
    assert_eq!(sandbox.read_file("notes.txt", 100).unwrap(), b"kept");
    assert!(!sh(&mut sandbox, "test -e /tmp/scratch").success());
}

#[test]
#[ignore = "needs a Docker daemon"]
fn the_wall_clock_budget_stops_the_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "");
    let mut sandbox =
        Sandbox::docker(&docker(), &spec(Duration::from_secs(4)), dir.path()).unwrap();
    sandbox
        .write_file("src/lib.rs", b"pub fn done() {}\n")
        .unwrap();

    let start = Instant::now();
    let long = sandbox.exec(&["sleep", "600"], None, MINUTE).unwrap();
    assert_eq!(long.status, ExecStatus::Expired);
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "{:?}",
        start.elapsed()
    );
    assert!(sandbox.expired());

    let next = sandbox.exec(&["true"], None, MINUTE).unwrap();
    assert_eq!(next.status, ExecStatus::Expired);

    // The work done so far can still be collected.
    let out = tempfile::tempdir().unwrap();
    sandbox.export(out.path()).unwrap();
    assert_eq!(
        fs::read_to_string(out.path().join("src/lib.rs")).unwrap(),
        "pub fn done() {}\n"
    );
}

#[test]
#[ignore = "needs a Docker daemon"]
fn sandboxes_share_nothing_and_export_only_files() {
    let docker = docker();
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "pub fn one() -> u8 { 1 }\n");
    // Build output and history on the host stay on the host.
    fs::create_dir_all(dir.path().join("target/debug")).unwrap();
    fs::write(dir.path().join("target/debug/stale"), "").unwrap();
    fs::create_dir_all(dir.path().join(".git")).unwrap();

    let mut a = Sandbox::docker(&docker, &spec(10 * MINUTE), dir.path()).unwrap();
    let mut b = Sandbox::docker(&docker, &spec(10 * MINUTE), dir.path()).unwrap();
    assert_eq!(stdout(&mut a, "ls -A /work"), "Cargo.toml\nsrc\n");

    a.write_file("src/extra.rs", b"// a's\n").unwrap();
    assert!(sh(&mut a, "cargo build -q && test -d /target/debug").success());
    assert!(
        !sh(&mut b, "test -e /work/src/extra.rs").success(),
        "b sees a's workspace"
    );
    assert_eq!(
        stdout(&mut b, "ls -A /target"),
        "",
        "b sees a's build output"
    );

    // Links an agent leaves behind are not followed out of the sandbox.
    assert!(
        sh(
            &mut a,
            "ln -s /etc/passwd /work/passwd && mkdir -p /work/d && ln -s / /work/d/root"
        )
        .success()
    );
    assert!(matches!(
        a.read_file("passwd", 1 << 20),
        Err(SandboxError::NotAFile(_))
    ));
    assert!(matches!(
        a.read_file("../etc/passwd", 1 << 20),
        Err(SandboxError::BadPath(_))
    ));

    let out = tempfile::tempdir().unwrap();
    let exported = a.export(out.path()).unwrap();
    let mut files: Vec<_> = exported
        .files
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    files.sort();
    assert_eq!(
        files,
        ["Cargo.lock", "Cargo.toml", "src/extra.rs", "src/lib.rs"]
    );
    let mut skipped: Vec<_> = exported
        .skipped
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    skipped.sort();
    assert_eq!(skipped, ["d/root", "passwd"]);
    assert!(!out.path().join("passwd").exists());
    assert!(!out.path().join("target").exists());

    // Dropping a sandbox removes its container.
    let id = a.id();
    drop(a);
    assert!(docker_inspect(&id).is_none());
}

fn docker_inspect(id: &str) -> Option<String> {
    let out = std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.Id}}", id])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
#[ignore = "needs a Docker daemon"]
fn per_command_environment_stays_with_its_command() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "");
    let mut sandbox = Sandbox::docker(&docker(), &spec(10 * MINUTE), dir.path()).unwrap();
    let out = sandbox
        .exec_env(
            &["sh", "-c", "echo \"$MOLDE_SECRET\""],
            &[("MOLDE_SECRET", "s3cret value")],
            None,
            MINUTE,
        )
        .unwrap();
    assert_eq!(out.stdout.text().trim(), "s3cret value");
    assert_eq!(
        stdout(&mut sandbox, "echo \"[$MOLDE_SECRET]\"").trim(),
        "[]"
    );
    assert!(matches!(
        sandbox.exec_env(&["true"], &[("BAD NAME", "x")], None, MINUTE),
        Err(SandboxError::BadEnvName(_))
    ));
}

/// Sends `CONNECT <target>` to the proxy from inside the sandbox and returns its status line.
fn connect_through_proxy(sandbox: &mut Sandbox, target: &str) -> String {
    let script = format!(
        "exec 3<>/dev/tcp/{PROXY_HOST}/{PROXY_PORT} || exit 9; \
         printf 'CONNECT {target} HTTP/1.1\\r\\nHost: {target}\\r\\n\\r\\n' >&3; \
         timeout 20 head -n 1 <&3"
    );
    let out = sandbox
        .exec(&["bash", "-c", &script], None, MINUTE)
        .unwrap();
    out.stdout.text().trim().to_owned()
}

#[test]
#[ignore = "needs a Docker daemon and network"]
fn an_egress_proxy_lets_through_only_its_hosts() {
    let docker = docker();
    let proxy = EgressProxy::start(&docker, &["api.anthropic.com"]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path(), "", "");
    let spec = SandboxSpec {
        network: Network::Egress(&proxy),
        ..spec(10 * MINUTE)
    };
    let mut sandbox = Sandbox::docker(&docker, &spec, dir.path()).unwrap();

    assert_eq!(
        stdout(&mut sandbox, "echo $HTTPS_PROXY").trim(),
        proxy.url()
    );
    let allowed = connect_through_proxy(&mut sandbox, "api.anthropic.com:443");
    assert!(allowed.contains(" 200"), "{allowed}");
    for refused in ["crates.io:443", "github.com:443", "api.anthropic.com:80"] {
        let line = connect_through_proxy(&mut sandbox, refused);
        assert!(!line.contains(" 200"), "{refused}: {line}");
    }
    // No way around the proxy: no DNS for outside names, no route out.
    assert!(!sh(&mut sandbox, "getent hosts crates.io").success());
    assert!(
        !sh(
            &mut sandbox,
            "timeout 5 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443'"
        )
        .success()
    );

    let log = proxy.log().unwrap();
    assert!(log.contains("CONNECT api.anthropic.com:443"), "{log}");
    assert!(log.contains("refused"), "{log}");

    // The network and the proxy go away with it.
    let network = proxy.network().to_owned();
    drop(sandbox);
    drop(proxy);
    assert!(
        std::process::Command::new("docker")
            .args(["network", "inspect", &network])
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true),
        "{network} still exists"
    );
}
