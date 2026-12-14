//! What an agent is asked to do.

use std::time::Duration;

use molde_core::config::{Blindness, RebuildConfig};
use molde_core::run::RebuildId;

/// The base instructions, versioned with molde (SPEC.md §5.3). `{visibility}` is replaced with
/// what the agent can see at the run's blindness level.
pub const REBUILD_PROMPT: &str = include_str!("../prompts/rebuild.md");

/// The longest a single `cargo test` may take, unless the wall-clock budget is shorter.
const TEST_TIMEOUT: Duration = Duration::from_secs(300);

/// Limits on one rebuild.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    pub max_turns: u32,
    /// `None`: no token limit beyond the cost limit.
    pub max_tokens: Option<u64>,
    pub max_cost_usd: f64,
    pub max_wall: Duration,
}

/// One rebuild to perform.
#[derive(Debug, Clone, PartialEq)]
pub struct RebuildTask {
    pub id: RebuildId,
    pub blindness: Blindness,
    /// The instructions to give the agent.
    pub instructions: String,
    pub budget: Budget,
    /// Varies per rebuild, for agents that can use one (SPEC.md §5.3, independence).
    pub seed: u64,
    /// The longest one `cargo test` may run.
    pub test_timeout: Duration,
}

impl RebuildTask {
    pub fn new(id: RebuildId, config: &RebuildConfig) -> Self {
        let max_wall = Duration::from_secs(config.max_wall_secs);
        Self {
            id,
            blindness: config.blindness,
            instructions: instructions(config.blindness),
            budget: Budget {
                max_turns: config.max_turns,
                max_tokens: None,
                max_cost_usd: config.max_cost_usd,
                max_wall,
            },
            seed: config.seed.wrapping_add(u64::from(id.index())),
            test_timeout: TEST_TIMEOUT.min(max_wall),
        }
    }
}

/// The instructions for a blindness level (SPEC.md §7).
pub fn instructions(blindness: Blindness) -> String {
    let visibility = match blindness {
        Blindness::L0 => {
            "function signatures, type definitions and the tests. Comments and documentation have \
             been removed."
        }
        Blindness::L1 => {
            "function signatures, type definitions, the tests and the documentation of public \
             items. Other comments have been removed."
        }
        Blindness::L2 => {
            "function signatures, type definitions, the tests, the documentation of public items \
             and the README. Other comments have been removed."
        }
    };
    REBUILD_PROMPT.replace("{visibility}", visibility)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_follow_the_configuration() {
        let config = RebuildConfig {
            max_wall_secs: 120,
            ..RebuildConfig::default()
        };
        let task = RebuildTask::new(RebuildId::new(3).unwrap(), &config);
        assert_eq!(task.seed, config.seed + 3);
        assert_eq!(task.budget.max_wall, Duration::from_secs(120));
        assert_eq!(task.test_timeout, Duration::from_secs(120));
        assert!(!task.instructions.contains("{visibility}"));
        assert!(task.instructions.contains("Do not hardcode test inputs"));
        assert!(instructions(Blindness::L2).contains("README"));
        assert!(!instructions(Blindness::L0).contains("README"));
    }
}
