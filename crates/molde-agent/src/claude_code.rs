//! `ClaudeCodeAgent`: the Claude Code CLI in headless mode, inside the rebuild sandbox
//! (SPEC.md §5.3, ADR-003).
//!
//! The CLI runs in a container made from the sandbox image plus a pinned Claude Code release.
//! The container sits on an internal network whose only way out is an egress proxy that allows
//! the API host. The credential is set for the CLI's command only. The CLI may use the file
//! tools and `cargo build`, `cargo check` and `cargo test`, nothing else; it reads no settings,
//! MCP servers or slash commands, and keeps no session. After it stops, molde puts back the tests
//! and anything outside `src/` the agent changed, then verifies the rebuild itself.
//!
//! The CLI's behavior was checked against release [`CLAUDE_CODE_VERSION`] (see ADR-003, "Verified
//! in T2.3"); a new release must be checked again before the pin moves.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use molde_core::run::{RebuildStatus, TokenUsage};
use molde_sandbox::{Docker, ExecOutput, ExecStatus, Sandbox, SandboxError, SandboxImage};
use serde::Deserialize;

use crate::guard::restore;
use crate::{AgentBackend, AgentError, RebuildOutcome, RebuildTask, io, verify};

/// The Claude Code release molde installs in the image.
pub const CLAUDE_CODE_VERSION: &str = "2.1.347";
/// The only host the rebuild sandbox may reach.
pub const API_HOST: &str = "api.anthropic.com";

/// Where the CLI keeps its state: on `/tmp`, which lives in memory and is wiped after each
/// command, since the root filesystem is read-only.
const CONFIG_DIR: &str = "/tmp/claude";

/// The built-in tools the agent gets.
const TOOLS: &str = "Read,Edit,Write,Glob,Grep,Bash";
/// What it may use without asking; anything else is denied (`--permission-mode dontAsk`).
const ALLOWED: [&str; 11] = [
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Bash(cargo build)",
    "Bash(cargo build *)",
    "Bash(cargo check)",
    "Bash(cargo check *)",
    "Bash(cargo test)",
    "Bash(cargo test *)",
];

/// Dockerfile steps that add the CLI to the sandbox image.
fn image_steps() -> String {
    format!(
        "USER root
RUN apt-get update \\
 && apt-get install -y --no-install-recommends curl ca-certificates \\
 && rm -rf /var/lib/apt/lists/* \\
 && curl -fsSL https://claude.ai/install.sh -o /tmp/install.sh \\
 && HOME=/tmp/cc bash /tmp/install.sh {CLAUDE_CODE_VERSION} \\
 && cp \"$(readlink -f /tmp/cc/.local/bin/claude)\" /usr/local/bin/claude \\
 && rm -rf /tmp/cc /tmp/install.sh \\
 && claude --version
USER 1000:1000
ENV CLAUDE_CONFIG_DIR={CONFIG_DIR} DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
"
    )
}

/// The sandbox image with Claude Code, built if it is not there yet (needs network).
pub fn claude_code_image(
    docker: &Docker,
    base: &SandboxImage,
) -> Result<SandboxImage, SandboxError> {
    base.derive(docker, "molde-claude-code", &image_steps())
}

/// What the CLI authenticates with. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// `CLAUDE_CODE_OAUTH_TOKEN`, from `claude setup-token`: a Claude subscription.
    OAuthToken(String),
    /// `ANTHROPIC_API_KEY`: API credits.
    ApiKey(String),
}

impl Credential {
    /// The variable it is passed as.
    pub fn variable(&self) -> &'static str {
        match self {
            Credential::OAuthToken(_) => "CLAUDE_CODE_OAUTH_TOKEN",
            Credential::ApiKey(_) => "ANTHROPIC_API_KEY",
        }
    }

    fn value(&self) -> &str {
        match self {
            Credential::OAuthToken(v) | Credential::ApiKey(v) => v,
        }
    }

    /// From molde's environment: `CLAUDE_CODE_OAUTH_TOKEN` first, then `ANTHROPIC_API_KEY`.
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        get("CLAUDE_CODE_OAUTH_TOKEN")
            .map(Credential::OAuthToken)
            .or_else(|| get("ANTHROPIC_API_KEY").map(Credential::ApiKey))
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Credential({}=<redacted>)", self.variable())
    }
}

/// Runs Claude Code headless in the rebuild sandbox.
#[derive(Debug, Clone)]
pub struct ClaudeCodeAgent {
    credential: Credential,
    /// `None`: the CLI's default model.
    model: Option<String>,
}

impl ClaudeCodeAgent {
    pub fn new(credential: Credential) -> Self {
        Self {
            credential,
            model: None,
        }
    }

    /// With the credential in molde's environment.
    pub fn from_env() -> Result<Self, AgentError> {
        Credential::from_env()
            .map(Self::new)
            .ok_or(AgentError::NoCredential)
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// The command line. The instructions go on stdin.
    pub fn argv(&self, task: &RebuildTask) -> Vec<String> {
        let mut argv: Vec<String> = ["claude", "--print", "--output-format", "json"]
            .map(String::from)
            .into();
        argv.extend(["--max-turns".into(), task.budget.max_turns.to_string()]);
        argv.extend([
            "--max-budget-usd".into(),
            format!("{:.2}", task.budget.max_cost_usd),
        ]);
        argv.extend(["--tools".into(), TOOLS.into()]);
        argv.push("--allowedTools".into());
        argv.extend(ALLOWED.map(String::from));
        argv.extend(
            [
                "--permission-mode",
                "dontAsk",
                "--setting-sources",
                "",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--no-session-persistence",
            ]
            .map(String::from),
        );
        if let Some(model) = &self.model {
            argv.extend(["--model".into(), model.clone()]);
        }
        argv
    }
}

impl AgentBackend for ClaudeCodeAgent {
    fn name(&self) -> &str {
        "claude-code"
    }

    fn rebuild(
        &self,
        task: &RebuildTask,
        sandbox: &mut Sandbox,
    ) -> Result<RebuildOutcome, AgentError> {
        if !sandbox.isolated() {
            return Err(AgentError::Agent(
                "claude-code runs only in a docker sandbox".into(),
            ));
        }
        let found = tempfile::tempdir().map_err(|e| io(Path::new("tempdir"), e))?;
        sandbox.export(found.path())?;

        let argv = self.argv(task);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let env = [(self.credential.variable(), self.credential.value())];
        let time = agent_time(sandbox.remaining(), task.test_timeout);
        let ran = sandbox.exec_env(&argv, &env, Some(task.instructions.as_bytes()), time)?;
        let report = Report::parse(&ran.stdout.text());
        if let Some(report) = &report
            && let Some(status @ (401 | 403)) = report.api_error_status
        {
            return Err(AgentError::Agent(format!(
                "Claude Code could not authenticate with {} (HTTP {status}): {}",
                self.credential.variable(),
                report.result
            )));
        }

        let restored = restore(sandbox, found.path())?;
        let verification = verify(sandbox, task.test_timeout)?;
        let status = combine(verification.status, &ran, report.as_ref());

        let mut summary = vec![match &report {
            Some(r) => r.describe(),
            None => no_report(&ran),
        }];
        if !restored.is_empty() {
            summary.push(restored.summary());
        }
        summary.push(verification.summary);
        Ok(RebuildOutcome {
            status,
            turns: report.as_ref().map_or(0, |r| r.num_turns),
            tokens: report.as_ref().and_then(Report::tokens),
            cost_usd: report.as_ref().and_then(|r| r.total_cost_usd),
            summary: summary.join("\n").trim().to_owned(),
        })
    }
}

/// How long the CLI may run: what is left of the wall-clock budget, less a reserve for molde's
/// own verification (two `cargo` commands), at most a third of it.
pub(crate) fn agent_time(remaining: Duration, test_timeout: Duration) -> Duration {
    remaining.saturating_sub((test_timeout * 2).min(remaining / 3))
}

/// The rebuild's status. molde's verification decides, except that a rebuild which fails it
/// because the agent ran out of time or budget is reported as such.
fn combine(verified: RebuildStatus, ran: &ExecOutput, report: Option<&Report>) -> RebuildStatus {
    if verified.is_success() {
        verified
    } else if matches!(ran.status, ExecStatus::TimedOut | ExecStatus::Expired) {
        RebuildStatus::Timeout
    } else if report.is_some_and(Report::hit_budget) {
        RebuildStatus::BudgetExhausted
    } else {
        verified
    }
}

fn no_report(ran: &ExecOutput) -> String {
    let status = match ran.status {
        ExecStatus::Exited(code) => format!("exit code {code}"),
        ExecStatus::TimedOut => "timed out".into(),
        ExecStatus::Expired => "wall-clock budget exhausted".into(),
    };
    let stderr = ran.stderr.text();
    let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    format!("no result from Claude Code ({status}) {}", tail.join(" | "))
        .trim()
        .to_owned()
}

/// The CLI's `--output-format json` result, as far as molde reads it. Every field is optional:
/// the format is the CLI's, not a stable API.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct Report {
    #[serde(default)]
    subtype: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    num_turns: u32,
    total_cost_usd: Option<f64>,
    usage: Option<Usage>,
    #[serde(default)]
    result: String,
    terminal_reason: Option<String>,
    api_error_status: Option<u16>,
    #[serde(default, rename = "modelUsage")]
    model_usage: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    permission_denials: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

impl Report {
    /// The result object in the CLI's stdout: the whole of it, or its last line.
    fn parse(stdout: &str) -> Option<Self> {
        let is_result =
            |v: &serde_json::Value| v.get("type").and_then(|t| t.as_str()) == Some("result");
        std::iter::once(stdout.trim())
            .chain(stdout.lines().rev().map(str::trim))
            .filter(|s| s.starts_with('{'))
            .filter_map(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .find(is_result)
            .and_then(|v| serde_json::from_value(v).ok())
    }

    /// Input counts every token sent, cached or not.
    fn tokens(&self) -> Option<TokenUsage> {
        self.usage.map(|u| TokenUsage {
            input: u.input_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens,
            output: u.output_tokens,
        })
    }

    /// The CLI stopped at `--max-turns` or `--max-budget-usd`.
    fn hit_budget(&self) -> bool {
        self.subtype.starts_with("error_max")
            || self
                .terminal_reason
                .as_deref()
                .is_some_and(|r| r.contains("max_turns") || r.contains("budget"))
    }

    fn describe(&self) -> String {
        let models: Vec<&str> = self.model_usage.keys().map(String::as_str).collect();
        let mut line = format!("claude-code {CLAUDE_CODE_VERSION}");
        if !models.is_empty() {
            line.push_str(&format!(" ({})", models.join(", ")));
        }
        line.push_str(&format!(": {} turns", self.num_turns));
        if let Some(cost) = self.total_cost_usd {
            line.push_str(&format!(", ${cost:.4}"));
        }
        let reason = self.terminal_reason.as_deref().unwrap_or("");
        line.push_str(format!(", {} {reason}", self.subtype).trim_end());
        if self.is_error {
            line.push_str(&format!(", error: {}", first_line(&self.result)));
        }
        if !self.permission_denials.is_empty() {
            line.push_str(&format!(
                ", {} tool calls denied",
                self.permission_denials.len()
            ));
        }
        line
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use molde_core::config::RebuildConfig;
    use molde_core::run::RebuildId;
    use molde_sandbox::Captured;

    use super::*;

    /// What release 2.1.347 printed for a run whose key was refused (trimmed).
    const AUTH_ERROR: &str = r#"{"duration_api_ms":0,"stop_reason":"stop_sequence","session_id":"c7e670be","total_cost_usd":0,"usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0},"modelUsage":{},"permission_denials":[],"terminal_reason":"api_error","is_error":true,"num_turns":1,"subtype":"success","api_error_status":401,"api_error_type":"authentication_error","result":"Invalid API key · Fix external API key","type":"result","duration_ms":345}"#;

    fn task() -> RebuildTask {
        RebuildTask::new(RebuildId::new(0).unwrap(), &RebuildConfig::default())
    }

    fn ran(status: ExecStatus) -> ExecOutput {
        ExecOutput {
            status,
            stdout: Captured::default(),
            stderr: Captured::default(),
            elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn the_command_line_restricts_the_agent() {
        let agent = ClaudeCodeAgent::new(Credential::ApiKey("k".into()));
        let argv = agent.argv(&task());
        let joined = argv.join(" ");
        for part in [
            "claude --print --output-format json",
            "--max-turns 30",
            "--max-budget-usd 2.00",
            "--tools Read,Edit,Write,Glob,Grep,Bash",
            "--permission-mode dontAsk",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-session-persistence",
        ] {
            assert!(joined.contains(part), "missing {part} in {joined}");
        }
        // No settings files at all, and only cargo in Bash.
        let sources = argv.iter().position(|a| a == "--setting-sources").unwrap();
        assert_eq!(argv[sources + 1], "");
        let bash: Vec<_> = argv.iter().filter(|a| a.starts_with("Bash(")).collect();
        assert!(!bash.is_empty());
        assert!(bash.iter().all(|a| a.starts_with("Bash(cargo ")));
        assert!(!joined.contains("skip-permissions"));
        // The key is never on the command line.
        assert!(!argv.iter().any(|a| a == "k"));
        assert!(!joined.contains("--model"));
        let with_model = agent.with_model("sonnet").argv(&task()).join(" ");
        assert!(with_model.ends_with("--model sonnet"));
    }

    #[test]
    fn credentials_come_from_the_environment_and_are_not_printed() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            Credential::from_lookup(env(&[
                ("ANTHROPIC_API_KEY", "key"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "token")
            ])),
            Some(Credential::OAuthToken("token".into()))
        );
        assert_eq!(
            Credential::from_lookup(env(&[
                ("ANTHROPIC_API_KEY", "key"),
                ("CLAUDE_CODE_OAUTH_TOKEN", " ")
            ])),
            Some(Credential::ApiKey("key".into()))
        );
        assert_eq!(Credential::from_lookup(env(&[])), None);
        let shown = format!("{:?}", Credential::ApiKey("sk-ant-secret".into()));
        assert!(!shown.contains("secret"), "{shown}");
        assert!(
            !format!(
                "{:?}",
                ClaudeCodeAgent::new(Credential::ApiKey("sk-x".into()))
            )
            .contains("sk-x")
        );
    }

    #[test]
    fn reports_are_read_from_the_output() {
        let report = Report::parse(AUTH_ERROR).unwrap();
        assert_eq!(report.api_error_status, Some(401));
        assert!(report.is_error);
        assert_eq!(report.num_turns, 1);
        assert_eq!(report.total_cost_usd, Some(0.0));
        assert!(!report.hit_budget());

        let ok = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":7,"total_cost_usd":0.4213,"usage":{"input_tokens":12,"cache_creation_input_tokens":3000,"cache_read_input_tokens":40000,"output_tokens":2500},"modelUsage":{"claude-sonnet-5-5":{}},"result":"Done."}"#;
        let noisy = format!("warning: something\n{ok}\n");
        let report = Report::parse(&noisy).unwrap();
        assert_eq!(
            report.tokens(),
            Some(TokenUsage {
                input: 43_012,
                output: 2500
            })
        );
        assert_eq!(
            report.describe(),
            format!(
                "claude-code {CLAUDE_CODE_VERSION} (claude-sonnet-5-5): 7 turns, $0.4213, success"
            )
        );
        assert!(Report::parse("").is_none());
        assert!(Report::parse("{\"type\":\"assistant\"}").is_none());

        let turns: Report =
            serde_json::from_str(r#"{"type":"result","subtype":"error_max_turns"}"#).unwrap();
        assert!(turns.hit_budget());
    }

    #[test]
    fn verification_decides_unless_the_agent_ran_out() {
        let budget = Report {
            subtype: "error_max_turns".into(),
            ..Report::default()
        };
        let exited = ran(ExecStatus::Exited(0));
        assert_eq!(
            combine(
                RebuildStatus::PassedVisible,
                &ran(ExecStatus::TimedOut),
                Some(&budget)
            ),
            RebuildStatus::PassedVisible
        );
        assert_eq!(
            combine(
                RebuildStatus::FailedVisible,
                &ran(ExecStatus::TimedOut),
                None
            ),
            RebuildStatus::Timeout
        );
        assert_eq!(
            combine(RebuildStatus::DidNotCompile, &exited, Some(&budget)),
            RebuildStatus::BudgetExhausted
        );
        assert_eq!(
            combine(
                RebuildStatus::FailedVisible,
                &exited,
                Some(&Report::default())
            ),
            RebuildStatus::FailedVisible
        );
    }

    #[test]
    fn verification_keeps_a_reserve() {
        let minute = Duration::from_secs(60);
        assert_eq!(agent_time(15 * minute, 5 * minute), 10 * minute);
        assert_eq!(agent_time(60 * minute, 5 * minute), 50 * minute);
        assert_eq!(agent_time(3 * minute, 5 * minute), 2 * minute);
        assert_eq!(agent_time(Duration::ZERO, minute), Duration::ZERO);
    }

    #[test]
    fn the_image_pins_the_release_and_keeps_the_sandbox_user() {
        let steps = image_steps();
        assert!(steps.contains(&format!("install.sh {CLAUDE_CODE_VERSION}")));
        assert!(steps.contains("USER 1000:1000"));
        assert!(
            steps
                .trim_end()
                .lines()
                .last()
                .unwrap()
                .contains("DISABLE_AUTOUPDATER=1")
        );
        assert!(steps.contains(&format!("CLAUDE_CONFIG_DIR={CONFIG_DIR}")));
    }
}
