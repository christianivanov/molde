//! The `AgentBackend` trait and its implementations (SPEC.md §5.3).
//!
//! An agent gets a [`RebuildTask`] and a [`Sandbox`] holding a fresh copy of the blank crate,
//! and leaves its rebuild in the sandbox's workspace. Whatever the agent says, molde checks the
//! result itself with [`verify`]: does it compile, and does it pass the visible tests.
//!
//! - [`MockAgent`] replays pre-written rebuilds. Every molde test uses it; it never calls an LLM.
//! - [`ClaudeCodeAgent`] runs the Claude Code CLI headless inside the rebuild sandbox, which
//!   reaches only the API through an egress proxy.
//! - `ApiAgent` (T2.4) is not built yet.
//!
//! An agent that runs code of its own puts its rebuild through [`restore`] before [`verify`]:
//! tests and everything outside `src/` go back to how the agent found them.

mod claude_code;
mod guard;
mod mock;
mod task;
mod verify;

use std::path::{Path, PathBuf};

use molde_core::config::AgentSpec;
use molde_core::run::{RebuildStatus, TokenUsage};
use molde_sandbox::{Sandbox, SandboxError};

pub use claude_code::{
    API_HOST, CLAUDE_CODE_VERSION, ClaudeCodeAgent, Credential, claude_code_image,
};
pub use guard::{Restored, restore};
pub use mock::{MockAgent, REBUILDS_DIR, splice_tests};
pub use task::{Budget, REBUILD_PROMPT, RebuildTask};
pub use verify::{Verification, verify};

/// How one rebuild went (SPEC.md §5.3).
#[derive(Debug, Clone, PartialEq)]
pub struct RebuildOutcome {
    pub status: RebuildStatus,
    pub turns: u32,
    /// `None` when the agent does not report tokens.
    pub tokens: Option<TokenUsage>,
    /// Estimated cost in US dollars; `None` when unknown.
    pub cost_usd: Option<f64>,
    /// A short summary of what the agent did and how the verification ended.
    pub summary: String,
}

/// Something that rebuilds a blank crate.
pub trait AgentBackend {
    fn name(&self) -> &str;
    /// Rebuilds the crate in `sandbox`. An error means the rebuild could not be attempted
    /// (a missing pre-written rebuild, a sandbox failure); a rebuild that fails is an outcome.
    fn rebuild(
        &self,
        task: &RebuildTask,
        sandbox: &mut Sandbox,
    ) -> Result<RebuildOutcome, AgentError>;
}

/// Why a rebuild could not be attempted.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}: cannot parse: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    #[error("no pre-written rebuild for rebuild {index}: {} has {available}", dir.display())]
    NoRebuild {
        index: u32,
        dir: PathBuf,
        available: usize,
    },
    #[error("the `{0}` agent is not implemented yet")]
    NotImplemented(String),
    #[error(
        "the claude-code agent needs a credential: set CLAUDE_CODE_OAUTH_TOKEN (from `claude \
         setup-token`, for a Claude subscription) or ANTHROPIC_API_KEY"
    )]
    NoCredential,
    #[error("{0}")]
    Agent(String),
}

pub(crate) fn io(path: &Path, source: std::io::Error) -> AgentError {
    AgentError::Io {
        path: path.to_owned(),
        source,
    }
}

/// The agent a `molde.toml` names. `target` is the crate under analysis: [`MockAgent`] reads its
/// rebuilds from `<target>/rebuilds/`.
pub fn agent_for(spec: &AgentSpec, target: &Path) -> Result<Box<dyn AgentBackend>, AgentError> {
    match spec {
        AgentSpec::Mock => Ok(Box::new(MockAgent::new(target.join(REBUILDS_DIR)))),
        AgentSpec::ClaudeCode => Ok(Box::new(ClaudeCodeAgent::from_env()?)),
        other => Err(AgentError::NotImplemented(other.to_string())),
    }
}
