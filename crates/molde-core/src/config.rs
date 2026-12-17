//! `molde.toml`: the run configuration (SPEC.md §9).
//!
//! Every section and field is optional and falls back to the defaults in [`Config::default`], which match
//! the file written by `molde init` ([`Config::default_toml`]). Unknown keys are rejected so that typos
//! are not silently ignored. [`Config::validate`] checks value ranges and reports every problem at once.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The configuration file name molde looks for.
pub const CONFIG_FILE_NAME: &str = "molde.toml";

/// Upper bound for `rebuild.n`: rebuild ids are two digits, `r00` to `r99`.
pub const MAX_REBUILDS: u32 = 100;

const DEFAULT_TOML: &str = include_str!("default_molde.toml");

/// The whole `molde.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub target: TargetConfig,
    pub rebuild: RebuildConfig,
    pub sandbox: SandboxConfig,
    pub diff: DiffConfig,
    pub calibrate: CalibrateConfig,
    pub classify: ClassifyConfig,
    pub propose: ProposeConfig,
}

/// `[target]`: which crate and which functions to analyze.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TargetConfig {
    /// Path to the target crate, relative to the configuration file.
    pub path: PathBuf,
    /// Module-path globs of the functions to analyze, such as `crate::parse::*`.
    pub include: Vec<String>,
    /// Module-path globs to leave out, applied after `include`.
    pub exclude: Vec<String>,
}

impl Default for TargetConfig {
    fn default() -> Self {
        Self {
            path: PathBuf::from("."),
            include: vec!["crate::**".to_owned()],
            exclude: Vec::new(),
        }
    }
}

/// `[rebuild]`: how many rebuilds, by which agents, under which budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RebuildConfig {
    pub n: u32,
    pub agents: Vec<AgentSpec>,
    pub blindness: Blindness,
    pub max_turns: u32,
    pub max_wall_secs: u64,
    /// Hard stop per rebuild, in US dollars.
    pub max_cost_usd: f64,
    /// Share of the tests held back from agents, in `[0, 1)`.
    pub hidden_ratio: f64,
    pub seed: u64,
    pub obfuscate: Obfuscate,
}

impl Default for RebuildConfig {
    fn default() -> Self {
        Self {
            n: 5,
            agents: vec![AgentSpec::ClaudeCode],
            blindness: Blindness::default(),
            max_turns: 30,
            max_wall_secs: 900,
            max_cost_usd: 2.0,
            hidden_ratio: 0.2,
            seed: 42,
            obfuscate: Obfuscate::default(),
        }
    }
}

/// Which agent performs a rebuild.
///
/// Written in `molde.toml` as `"mock"`, `"claude-code"` or `"api:<provider>:<model>"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum AgentSpec {
    /// Replays a pre-written rebuild from the fixtures. Never calls an LLM.
    Mock,
    /// The Claude Code CLI in headless mode.
    ClaudeCode,
    /// molde's own agent loop against an LLM API.
    Api {
        provider: ApiProvider,
        model: String,
    },
}

/// The LLM API an [`AgentSpec::Api`] agent talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiProvider {
    Anthropic,
    /// Any OpenAI-compatible endpoint.
    OpenAi,
}

impl ApiProvider {
    fn as_str(self) -> &'static str {
        match self {
            ApiProvider::Anthropic => "anthropic",
            ApiProvider::OpenAi => "openai",
        }
    }
}

/// Why an agent string could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentSpecError {
    #[error(
        "unknown agent `{0}`: expected \"mock\", \"claude-code\" or \"api:<provider>:<model>\""
    )]
    Unknown(String),
    #[error("unknown API provider `{0}`: expected \"anthropic\" or \"openai\"")]
    UnknownProvider(String),
    #[error("agent `{0}` names no model: expected \"api:<provider>:<model>\"")]
    MissingModel(String),
}

impl FromStr for AgentSpec {
    type Err = AgentSpecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mock" => return Ok(AgentSpec::Mock),
            "claude-code" => return Ok(AgentSpec::ClaudeCode),
            _ => {}
        }
        let Some(rest) = s.strip_prefix("api:") else {
            return Err(AgentSpecError::Unknown(s.to_owned()));
        };
        let (provider, model) = rest.split_once(':').unwrap_or((rest, ""));
        let provider = match provider {
            "anthropic" => ApiProvider::Anthropic,
            "openai" => ApiProvider::OpenAi,
            other => return Err(AgentSpecError::UnknownProvider(other.to_owned())),
        };
        if model.trim().is_empty() {
            return Err(AgentSpecError::MissingModel(s.to_owned()));
        }
        Ok(AgentSpec::Api {
            provider,
            model: model.to_owned(),
        })
    }
}

impl TryFrom<String> for AgentSpec {
    type Error = AgentSpecError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<AgentSpec> for String {
    fn from(spec: AgentSpec) -> Self {
        spec.to_string()
    }
}

impl fmt::Display for AgentSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentSpec::Mock => f.write_str("mock"),
            AgentSpec::ClaudeCode => f.write_str("claude-code"),
            AgentSpec::Api { provider, model } => write!(f, "api:{}:{model}", provider.as_str()),
        }
    }
}

/// How much context the agent sees (SPEC.md §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Blindness {
    /// Signatures, type definitions and visible tests. No comments, no docs.
    #[default]
    L0,
    /// L0 plus doc comments on public items.
    L1,
    /// L1 plus the README.
    L2,
}

/// Whether to rename identifiers before agents see the crate (SPEC.md §5.1.6, §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Obfuscate {
    /// On for third-party or memorization-flagged crates.
    #[default]
    Auto,
    On,
    Off,
}

/// `[sandbox]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfig {
    pub backend: SandboxBackend,
}

/// Where rebuilds run (SPEC.md §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxBackend {
    #[default]
    Docker,
    /// Bubblewrap, Linux only.
    Bwrap,
    /// No isolation. Local development only.
    None,
}

/// `[diff]`: the differential harness budget and normalizers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    pub cases_per_fn: u32,
    pub max_collection_len: usize,
    pub max_string_len: usize,
    pub timeout_ms: u64,
    /// Normalizers keyed by function path, such as `crate::stats::mean`.
    pub normalize: BTreeMap<String, NormalizeConfig>,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            cases_per_fn: 2000,
            max_collection_len: 64,
            max_string_len: 64,
            timeout_ms: 200,
            normalize: BTreeMap::new(),
        }
    }
}

/// How to compare the observations of one function (SPEC.md §5.4.3).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NormalizeConfig {
    /// Floats are equal if they are at most this many ULPs apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub float_ulps: Option<u32>,
    /// Floats are equal if they differ by at most this much.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub float_epsilon: Option<f64>,
    /// Compare collections as multisets, ignoring order.
    pub unordered: bool,
    /// Compare `Err` values by enum variant only.
    pub err_variant_only: bool,
    /// Compare panic messages, not only the fact that a panic happened.
    pub compare_panic_messages: bool,
}

/// `[classify]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClassifyConfig {
    pub consensus_k: ConsensusK,
}

/// How many rebuilds must agree with each other, against the original, for a surprise (SPEC.md §5.5).
///
/// Written as `"auto"` or as a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "RawConsensusK", into = "RawConsensusK")]
pub enum ConsensusK {
    /// ⌈2n/3⌉, and at least 3.
    #[default]
    Auto,
    Fixed(u32),
}

impl ConsensusK {
    /// The number of agreeing rebuilds required when `n` rebuilds succeeded.
    ///
    /// With `Auto` and fewer than 3 rebuilds, the result exceeds `n`: no surprise can be declared.
    pub fn resolve(self, n: u32) -> u32 {
        match self {
            ConsensusK::Fixed(k) => k,
            ConsensusK::Auto => n.saturating_mul(2).div_ceil(3).max(3),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RawConsensusK {
    Number(u32),
    Text(String),
}

impl TryFrom<RawConsensusK> for ConsensusK {
    type Error = String;

    fn try_from(raw: RawConsensusK) -> Result<Self, Self::Error> {
        match raw {
            RawConsensusK::Number(k) => Ok(ConsensusK::Fixed(k)),
            RawConsensusK::Text(s) if s == "auto" => Ok(ConsensusK::Auto),
            RawConsensusK::Text(s) => Err(format!(
                "invalid consensus_k `{s}`: expected \"auto\" or a number"
            )),
        }
    }
}

impl From<ConsensusK> for RawConsensusK {
    fn from(k: ConsensusK) -> Self {
        match k {
            ConsensusK::Auto => RawConsensusK::Text("auto".to_owned()),
            ConsensusK::Fixed(k) => RawConsensusK::Number(k),
        }
    }
}

/// `[calibrate]`: the sensitivity check (SPEC.md §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CalibrateConfig {
    /// Mutants per function, at most.
    pub mutants_per_fn: u32,
    /// The share of a function's mutants the harness must catch for its silence to count.
    pub min_kill_rate: f64,
}

impl Default for CalibrateConfig {
    fn default() -> Self {
        Self {
            mutants_per_fn: 8,
            min_kill_rate: 0.5,
        }
    }
}

/// `[propose]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProposeConfig {
    /// Ask an agent to generalize each gap into a property test.
    pub generalize: bool,
}

impl Default for ProposeConfig {
    fn default() -> Self {
        Self { generalize: true }
    }
}

/// One problem found by [`Config::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// The offending key, such as `rebuild.n` or `target.include[1]`.
    pub field: String,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// Why a configuration could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{origin} is not a valid molde configuration")]
    Syntax {
        origin: String,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("{origin} has invalid values:\n{}", format_issues(issues))]
    Invalid { origin: String, issues: Vec<Issue> },
}

fn format_issues(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|issue| format!("  - {issue}"))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Config {
    /// The commented default `molde.toml`, as written by `molde init`.
    pub fn default_toml() -> &'static str {
        DEFAULT_TOML
    }

    /// Reads, parses and validates a configuration file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text, &path.display().to_string())
    }

    /// Parses and validates a configuration given as text.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        Self::parse(text, "configuration")
    }

    fn parse(text: &str, origin: &str) -> Result<Self, ConfigError> {
        let config: Config = toml::from_str(text).map_err(|source| ConfigError::Syntax {
            origin: origin.to_owned(),
            source: Box::new(source),
        })?;
        let issues = config.validate();
        if issues.is_empty() {
            Ok(config)
        } else {
            Err(ConfigError::Invalid {
                origin: origin.to_owned(),
                issues,
            })
        }
    }

    /// Checks value ranges and patterns. Returns every problem found; empty means valid.
    pub fn validate(&self) -> Vec<Issue> {
        let mut issues = Issues::default();

        let target = &self.target;
        if target.include.is_empty() {
            issues.push("target.include", "must list at least one pattern");
        }
        for (field, patterns) in [("include", &target.include), ("exclude", &target.exclude)] {
            for (i, pattern) in patterns.iter().enumerate() {
                if let Err(message) = check_path(pattern, true) {
                    issues.push(format!("target.{field}[{i}]"), message);
                }
            }
        }

        let rebuild = &self.rebuild;
        if !(1..=MAX_REBUILDS).contains(&rebuild.n) {
            issues.push(
                "rebuild.n",
                format!("must be between 1 and {MAX_REBUILDS}, got {}", rebuild.n),
            );
        }
        if rebuild.agents.is_empty() {
            issues.push("rebuild.agents", "must list at least one agent");
        }
        if rebuild.max_turns == 0 {
            issues.push("rebuild.max_turns", "must be at least 1");
        }
        if rebuild.max_wall_secs == 0 {
            issues.push("rebuild.max_wall_secs", "must be at least 1");
        }
        if !(rebuild.max_cost_usd.is_finite() && rebuild.max_cost_usd > 0.0) {
            issues.push(
                "rebuild.max_cost_usd",
                format!("must be a positive amount, got {}", rebuild.max_cost_usd),
            );
        }
        if !(0.0..1.0).contains(&rebuild.hidden_ratio) {
            issues.push(
                "rebuild.hidden_ratio",
                format!(
                    "must be at least 0 and below 1, got {}",
                    rebuild.hidden_ratio
                ),
            );
        }

        let diff = &self.diff;
        for (field, value) in [
            ("cases_per_fn", u64::from(diff.cases_per_fn)),
            ("max_collection_len", diff.max_collection_len as u64),
            ("max_string_len", diff.max_string_len as u64),
            ("timeout_ms", diff.timeout_ms),
        ] {
            if value == 0 {
                issues.push(format!("diff.{field}"), "must be at least 1");
            }
        }
        for (path, normalize) in &diff.normalize {
            let field = format!("diff.normalize.\"{path}\"");
            if let Err(message) = check_path(path, false) {
                issues.push(field.clone(), message);
            }
            if normalize.float_ulps.is_some() && normalize.float_epsilon.is_some() {
                issues.push(field.clone(), "set float_ulps or float_epsilon, not both");
            }
            if let Some(epsilon) = normalize.float_epsilon
                && !(epsilon.is_finite() && epsilon > 0.0)
            {
                issues.push(
                    format!("{field}.float_epsilon"),
                    format!("must be a positive number, got {epsilon}"),
                );
            }
        }

        let calibrate = &self.calibrate;
        if calibrate.mutants_per_fn == 0 {
            issues.push("calibrate.mutants_per_fn", "must be at least 1");
        }
        if !(0.0..=1.0).contains(&calibrate.min_kill_rate) {
            issues.push(
                "calibrate.min_kill_rate",
                format!("must be between 0 and 1, got {}", calibrate.min_kill_rate),
            );
        }

        if let ConsensusK::Fixed(k) = self.classify.consensus_k
            && (k < 2 || k > rebuild.n)
        {
            issues.push(
                "classify.consensus_k",
                format!("must be between 2 and rebuild.n ({}), got {k}", rebuild.n),
            );
        }

        issues.0
    }
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn push(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.0.push(Issue {
            field: field.into(),
            message: message.into(),
        });
    }
}

/// Checks a module path such as `crate::stats::mean`, or a glob such as `crate::parse::**` if
/// `glob` is set. Matching itself is done by molde-extract; this only rejects malformed paths.
fn check_path(path: &str, glob: bool) -> Result<(), String> {
    let mut segments = path.split("::");
    if segments.next() != Some("crate") {
        return Err(format!("`{path}` must start with `crate::`"));
    }
    let mut count = 0;
    for segment in segments {
        count += 1;
        let ident_chars = |extra: char| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == extra)
                && !segment.starts_with(|c: char| c.is_ascii_digit())
        };
        let wildcard = glob
            && (segment == "**"
                || (segment.contains('*') && !segment.contains("**") && ident_chars('*')));
        let ident = ident_chars('_');
        if !(wildcard || ident) {
            return Err(format!("`{path}` has an invalid segment `{segment}`"));
        }
    }
    if count == 0 {
        return Err(format!("`{path}` must name something after `crate::`"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example from SPEC.md §9, verbatim.
    const SPEC_EXAMPLE: &str = r#"
[target]
path = "."
include = ["crate::**"]
exclude = ["crate::internal::**"]

[rebuild]
n = 5
agents = ["claude-code"]          # or "api:anthropic:<model>", "mock"
blindness = "L0"
max_turns = 30
max_wall_secs = 900
max_cost_usd = 2.0                # per rebuild; hard stop
hidden_ratio = 0.2
seed = 42
obfuscate = "auto"                # auto | on | off

[sandbox]
backend = "docker"                # docker | bwrap | none

[diff]
cases_per_fn = 2000
max_collection_len = 64
max_string_len = 64
timeout_ms = 200

[diff.normalize."crate::stats::mean"]
float_ulps = 4

[classify]
consensus_k = "auto"

[propose]
generalize = true
"#;

    fn invalid_fields(text: &str) -> Vec<String> {
        match Config::from_toml_str(text) {
            Err(ConfigError::Invalid { issues, .. }) => {
                issues.into_iter().map(|issue| issue.field).collect()
            }
            other => panic!("expected validation issues, got {other:?}"),
        }
    }

    #[test]
    fn default_file_matches_default_config() {
        let parsed = Config::from_toml_str(Config::default_toml()).unwrap();
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::from_toml_str("").unwrap(), Config::default());
    }

    #[test]
    fn spec_example_parses() {
        let config = Config::from_toml_str(SPEC_EXAMPLE).unwrap();
        assert_eq!(config.target.exclude, ["crate::internal::**"]);
        assert_eq!(
            config.diff.normalize["crate::stats::mean"],
            NormalizeConfig {
                float_ulps: Some(4),
                ..NormalizeConfig::default()
            }
        );
    }

    #[test]
    fn partial_override_keeps_other_defaults() {
        let config = Config::from_toml_str(
            r#"
            [rebuild]
            n = 9
            agents = ["mock", "api:anthropic:some-model"]
            blindness = "L1"
            [sandbox]
            backend = "none"
            "#,
        )
        .unwrap();
        assert_eq!(config.rebuild.n, 9);
        assert_eq!(config.rebuild.blindness, Blindness::L1);
        assert_eq!(
            config.rebuild.agents,
            [
                AgentSpec::Mock,
                AgentSpec::Api {
                    provider: ApiProvider::Anthropic,
                    model: "some-model".to_owned()
                }
            ]
        );
        assert_eq!(config.sandbox.backend, SandboxBackend::None);
        assert_eq!(config.rebuild.max_turns, 30);
        assert_eq!(config.diff, DiffConfig::default());
    }

    #[test]
    fn serializing_and_parsing_round_trips() {
        let mut config = Config::from_toml_str(SPEC_EXAMPLE).unwrap();
        config.classify.consensus_k = ConsensusK::Fixed(4);
        config.rebuild.agents.push(AgentSpec::Api {
            provider: ApiProvider::OpenAi,
            model: "m:with:colons".to_owned(),
        });
        let text = toml::to_string(&config).unwrap();
        assert_eq!(Config::from_toml_str(&text).unwrap(), config);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        for text in [
            "[rebuild]\nnn = 5",
            "[rebuidl]\nn = 5",
            "[diff.normalize.\"crate::f\"]\nfloat_ulp = 4",
        ] {
            assert!(
                matches!(Config::from_toml_str(text), Err(ConfigError::Syntax { .. })),
                "accepted: {text}"
            );
        }
    }

    #[test]
    fn wrong_types_are_syntax_errors() {
        let err = Config::from_toml_str("[rebuild]\nn = \"five\"").unwrap_err();
        assert!(matches!(err, ConfigError::Syntax { .. }), "{err:?}");
    }

    #[test]
    fn every_invalid_value_is_reported_at_once() {
        let fields = invalid_fields(
            r#"
            [target]
            include = []
            exclude = ["internal::**"]
            [rebuild]
            n = 0
            agents = []
            max_turns = 0
            max_wall_secs = 0
            max_cost_usd = -1.0
            hidden_ratio = 1.0
            [diff]
            cases_per_fn = 0
            max_collection_len = 0
            max_string_len = 0
            timeout_ms = 0
            [diff.normalize."crate::f"]
            float_ulps = 4
            float_epsilon = 0.0
            [calibrate]
            mutants_per_fn = 0
            min_kill_rate = 1.5
            "#,
        );
        assert_eq!(
            fields,
            [
                "target.include",
                "target.exclude[0]",
                "rebuild.n",
                "rebuild.agents",
                "rebuild.max_turns",
                "rebuild.max_wall_secs",
                "rebuild.max_cost_usd",
                "rebuild.hidden_ratio",
                "diff.cases_per_fn",
                "diff.max_collection_len",
                "diff.max_string_len",
                "diff.timeout_ms",
                "diff.normalize.\"crate::f\"",
                "diff.normalize.\"crate::f\".float_epsilon",
                "calibrate.mutants_per_fn",
                "calibrate.min_kill_rate",
            ]
        );
    }

    #[test]
    fn invalid_error_message_lists_issues() {
        let err = Config::from_toml_str("[rebuild]\nn = 0\nmax_turns = 0").unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("  - rebuild.n: must be between 1 and 100, got 0"),
            "{message}"
        );
        assert!(
            message.contains("  - rebuild.max_turns: must be at least 1"),
            "{message}"
        );
    }

    #[test]
    fn rebuild_count_is_capped_at_one_hundred() {
        assert!(Config::from_toml_str("[rebuild]\nn = 100").is_ok());
        assert_eq!(invalid_fields("[rebuild]\nn = 101"), ["rebuild.n"]);
    }

    #[test]
    fn hidden_ratio_zero_is_allowed() {
        assert!(Config::from_toml_str("[rebuild]\nhidden_ratio = 0.0").is_ok());
    }

    #[test]
    fn path_patterns() {
        for ok in [
            "crate::**",
            "crate::a::*",
            "crate::a::parse_*",
            "crate::m2::f",
        ] {
            assert_eq!(check_path(ok, true), Ok(()), "{ok}");
        }
        for bad in [
            "crate",
            "crate::",
            "a::b",
            "crate::a::::b",
            "crate::a b",
            "crate::1a",
            "crate::a***",
        ] {
            assert!(check_path(bad, true).is_err(), "{bad}");
        }
        assert!(check_path("crate::a::*", false).is_err());
        assert!(check_path("crate::stats::mean", false).is_ok());
    }

    #[test]
    fn agent_specs() {
        for (text, spec) in [
            ("mock", AgentSpec::Mock),
            ("claude-code", AgentSpec::ClaudeCode),
            (
                "api:openai:gpt-x",
                AgentSpec::Api {
                    provider: ApiProvider::OpenAi,
                    model: "gpt-x".to_owned(),
                },
            ),
        ] {
            assert_eq!(text.parse::<AgentSpec>().unwrap(), spec);
            assert_eq!(spec.to_string(), text);
        }
        assert_eq!(
            "claude".parse::<AgentSpec>(),
            Err(AgentSpecError::Unknown("claude".to_owned()))
        );
        assert_eq!(
            "api:google:m".parse::<AgentSpec>(),
            Err(AgentSpecError::UnknownProvider("google".to_owned()))
        );
        for no_model in ["api:anthropic", "api:anthropic:", "api:anthropic: "] {
            assert!(matches!(
                no_model.parse::<AgentSpec>(),
                Err(AgentSpecError::MissingModel(_))
            ));
        }
    }

    #[test]
    fn unknown_agent_is_reported_with_its_name() {
        let err = Config::from_toml_str("[rebuild]\nagents = [\"gpt\"]").unwrap_err();
        let ConfigError::Syntax { source, .. } = err else {
            panic!("expected a syntax error, got {err:?}");
        };
        assert!(
            source.to_string().contains("unknown agent `gpt`"),
            "{source}"
        );
    }

    #[test]
    fn consensus_k_auto_follows_the_spec() {
        // ⌈2n/3⌉, at least 3.
        for (n, k) in [
            (1, 3),
            (3, 3),
            (4, 3),
            (5, 4),
            (6, 4),
            (9, 6),
            (10, 7),
            (100, 67),
        ] {
            assert_eq!(ConsensusK::Auto.resolve(n), k, "n = {n}");
        }
        assert_eq!(ConsensusK::Fixed(2).resolve(5), 2);
    }

    #[test]
    fn consensus_k_accepts_auto_or_a_number() {
        let config = Config::from_toml_str("[classify]\nconsensus_k = 3").unwrap();
        assert_eq!(config.classify.consensus_k, ConsensusK::Fixed(3));
        assert!(matches!(
            Config::from_toml_str("[classify]\nconsensus_k = \"most\""),
            Err(ConfigError::Syntax { .. })
        ));
    }

    #[test]
    fn fixed_consensus_k_must_be_reachable() {
        assert_eq!(
            invalid_fields("[classify]\nconsensus_k = 6"),
            ["classify.consensus_k"]
        );
        assert_eq!(
            invalid_fields("[classify]\nconsensus_k = 1"),
            ["classify.consensus_k"]
        );
        assert!(Config::from_toml_str("[classify]\nconsensus_k = 5").is_ok());
    }

    #[test]
    fn load_reports_missing_file_with_its_path() {
        let err = Config::load(Path::new("/nonexistent/molde.toml")).unwrap_err();
        assert!(matches!(err, ConfigError::Read { .. }));
        assert_eq!(err.to_string(), "cannot read /nonexistent/molde.toml");
    }
}
