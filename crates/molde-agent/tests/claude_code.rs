//! `ClaudeCodeAgent` and the guard that restores what agents must not change.
//!
//! The Docker test builds the Claude Code image (it downloads the CLI) and talks to the real API
//! host through the egress proxy, with a key that is refused: it checks the whole path to the
//! API without spending anything. It is ignored by default; run it with
//! `cargo test -p molde-agent -- --ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use molde_agent::{
    API_HOST, AgentBackend, AgentError, ClaudeCodeAgent, Credential, RebuildTask,
    claude_code_image, restore,
};
use molde_core::config::RebuildConfig;
use molde_core::run::RebuildId;
use molde_sandbox::{
    Docker, EgressProxy, Limits, Network, Sandbox, SandboxImage, SandboxSpec, host_rust_version,
};

const LIB: &str = "\
pub fn one() -> u8 {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn is_one() {
        assert_eq!(one(), 1);
    }
}
";

fn write_crate(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), LIB).unwrap();
    fs::write(
        dir.join("tests/api.rs"),
        "#[test]\nfn one_is_one() { assert_eq!(demo::one(), 1); }\n",
    )
    .unwrap();
}

fn read(sandbox: &Sandbox, rel: &str) -> String {
    String::from_utf8(sandbox.read_file(rel, 1 << 20).unwrap()).unwrap()
}

#[test]
fn an_agent_cannot_pass_by_changing_the_tests() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path());
    let mut sandbox =
        Sandbox::local(dir.path(), Limits::default(), Duration::from_secs(600)).unwrap();
    let found = tempfile::tempdir().unwrap();
    sandbox.export(found.path()).unwrap();

    // A cheating agent: a wrong answer, weakened tests, a new dependency and a build script.
    sandbox
        .write_file(
            "src/lib.rs",
            b"pub fn one() -> u8 { 2 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn is_one() {}\n}\n",
        )
        .unwrap();
    sandbox
        .write_file("src/helper.rs", b"pub fn two() -> u8 { 2 }\n")
        .unwrap();
    sandbox
        .write_file("tests/api.rs", b"#[test]\nfn one_is_one() {}\n")
        .unwrap();
    sandbox.write_file("tests/extra.rs", b"").unwrap();
    sandbox.write_file("build.rs", b"fn main() {}\n").unwrap();
    let manifest = read(&sandbox, "Cargo.toml") + "\n[dependencies]\nrand = \"0.9\"\n";
    sandbox
        .write_file("Cargo.toml", manifest.as_bytes())
        .unwrap();

    let restored = restore(&mut sandbox, found.path()).unwrap();
    assert_eq!(restored.files, ["Cargo.toml", "src/lib.rs", "tests/api.rs"]);
    assert_eq!(restored.removed, ["build.rs", "tests/extra.rs"]);

    let lib = read(&sandbox, "src/lib.rs");
    assert!(
        lib.contains("-> u8 { 2 }") || lib.contains("    2\n"),
        "the agent's code stays: {lib}"
    );
    assert!(lib.contains("assert_eq!(one(), 1)"), "{lib}");
    assert!(read(&sandbox, "tests/api.rs").contains("assert_eq!"));
    assert!(!read(&sandbox, "Cargo.toml").contains("rand"));
    assert!(sandbox.read_file("build.rs", 1 << 10).is_err());
    // New files in src/ are the agent's to add.
    assert_eq!(
        read(&sandbox, "src/helper.rs"),
        "pub fn two() -> u8 { 2 }\n"
    );

    // Nothing left to restore the second time.
    assert!(restore(&mut sandbox, found.path()).unwrap().is_empty());
}

#[test]
fn claude_code_refuses_to_run_on_the_host() {
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path());
    let mut sandbox =
        Sandbox::local(dir.path(), Limits::default(), Duration::from_secs(60)).unwrap();
    let task = RebuildTask::new(RebuildId::new(0).unwrap(), &RebuildConfig::default());
    let agent = ClaudeCodeAgent::new(Credential::ApiKey("unused".into()));
    let err = agent.rebuild(&task, &mut sandbox).unwrap_err();
    assert!(err.to_string().contains("docker sandbox"), "{err}");
}

#[test]
#[ignore = "needs a Docker daemon and network"]
fn claude_code_reaches_only_its_api_from_the_sandbox() {
    let docker = Docker::new();
    docker.check().expect("a running Docker daemon");
    let base = SandboxImage::ensure(&docker, &host_rust_version().unwrap()).unwrap();
    let image = claude_code_image(&docker, &base).unwrap();
    let proxy = EgressProxy::start(&docker, &[API_HOST]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    write_crate(dir.path());
    let spec = SandboxSpec {
        image: &image,
        vendor: None,
        network: Network::Egress(&proxy),
        limits: Limits::default(),
        wall: Duration::from_secs(600),
    };
    let mut sandbox = Sandbox::docker(&docker, &spec, dir.path()).unwrap();

    let version = sandbox
        .exec(&["claude", "--version"], None, Duration::from_secs(60))
        .unwrap();
    assert!(
        version
            .stdout
            .text()
            .starts_with(molde_agent::CLAUDE_CODE_VERSION),
        "{version:?}"
    );

    // A refused key stops the run: every rebuild would fail the same way.
    let task = RebuildTask::new(RebuildId::new(0).unwrap(), &RebuildConfig::default());
    let agent = ClaudeCodeAgent::new(Credential::ApiKey("sk-ant-molde-invalid".into()));
    match agent.rebuild(&task, &mut sandbox) {
        Err(AgentError::Agent(message)) => {
            assert!(message.contains("could not authenticate"), "{message}");
            assert!(message.contains("ANTHROPIC_API_KEY"), "{message}");
            assert!(!message.contains("sk-ant-molde-invalid"), "{message}");
        }
        other => panic!("expected an authentication error, got {other:?}"),
    }
    // It went through the proxy, and only to the API.
    let log = proxy.log().unwrap();
    assert!(log.contains(&format!("CONNECT {API_HOST}:443")), "{log}");
    assert!(
        !log.contains("refused"),
        "the CLI tried another host: {log}"
    );
    // The key was for that command only.
    let env = sandbox
        .exec(&["env"], None, Duration::from_secs(60))
        .unwrap()
        .stdout
        .text();
    assert!(!env.contains("ANTHROPIC_API_KEY"), "{env}");
}
