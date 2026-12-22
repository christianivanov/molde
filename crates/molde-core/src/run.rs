//! The run model: `run.json`, run and rebuild identifiers, and the run directory layout (SPEC.md §4.1).
//!
//! `run.json` records everything needed to reproduce a run from its cached rebuilds: the configuration
//! snapshot (with the seed and blindness level), tool versions, and the outcome and cost of every rebuild.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::macros::format_description;

use crate::config::{AgentSpec, Config, MAX_REBUILDS, SandboxBackend};

/// The file in each rebuild's directory that records how the rebuild went.
pub const REBUILD_RECORD: &str = "molde-rebuild.json";

/// The `run.json` schema version this build reads and writes.
pub const RUN_SCHEMA_VERSION: u32 = 1;

/// Where runs are stored, relative to the target crate.
pub const RUNS_DIR: &str = ".molde/runs";

const RUN_ID_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]-[minute]-[second]Z");

/// Why an identifier could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("invalid run id `{0}`: expected a UTC time as YYYY-MM-DDTHH-MM-SSZ")]
    Run(String),
    #[error("invalid rebuild id `{0}`: expected r00 to r99")]
    Rebuild(String),
}

/// Identifies a run: its UTC start time, such as `2026-12-13T01-50-00Z`. Safe in file names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunId(String);

impl RunId {
    /// The id for a run started at `time`, which is converted to UTC.
    pub fn from_time(time: OffsetDateTime) -> Self {
        let utc = time.to_offset(time::UtcOffset::UTC);
        let text = utc.format(RUN_ID_FORMAT).unwrap_or_else(|_| {
            // Formatting only fails for years outside 0..=9999. Fall back to the epoch seconds.
            utc.unix_timestamp().to_string()
        });
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for RunId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        time::PrimitiveDateTime::parse(s, RUN_ID_FORMAT)
            .map(|_| Self(s.to_owned()))
            .map_err(|_| IdError::Run(s.to_owned()))
    }
}

impl TryFrom<String> for RunId {
    type Error = IdError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<RunId> for String {
    fn from(id: RunId) -> Self {
        id.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identifies one rebuild within a run: `r00` to `r99`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RebuildId(u32);

impl RebuildId {
    /// The id of the rebuild at `index` (0-based). `None` if `index` is 100 or more.
    pub fn new(index: u32) -> Option<Self> {
        (index < MAX_REBUILDS).then_some(Self(index))
    }

    pub fn index(self) -> u32 {
        self.0
    }
}

impl FromStr for RebuildId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || IdError::Rebuild(s.to_owned());
        let digits = s.strip_prefix('r').ok_or_else(err)?;
        if digits.len() != 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(err());
        }
        digits.parse().map(Self).map_err(|_| err())
    }
}

impl TryFrom<String> for RebuildId {
    type Error = IdError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<RebuildId> for String {
    fn from(id: RebuildId) -> Self {
        id.to_string()
    }
}

impl fmt::Display for RebuildId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{:02}", self.0)
    }
}

/// How a rebuild ended (SPEC.md §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebuildStatus {
    /// Compiles and passes every visible test: a successful rebuild.
    PassedVisible,
    FailedVisible,
    DidNotCompile,
    BudgetExhausted,
    Timeout,
}

impl RebuildStatus {
    pub fn is_success(self) -> bool {
        self == RebuildStatus::PassedVisible
    }
}

/// Tokens an agent used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
}

/// One rebuild's outcome and cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebuildRecord {
    pub id: RebuildId,
    pub agent: AgentSpec,
    pub status: RebuildStatus,
    pub turns: u32,
    /// `None` when the agent does not report tokens.
    pub tokens: Option<TokenUsage>,
    /// Estimated cost in US dollars; `None` when unknown.
    pub cost_usd: Option<f64>,
    pub wall_secs: f64,
}

/// Versions of the tools a run used.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Toolchain {
    /// Output of `rustc --version`.
    pub rustc: Option<String>,
    /// Output of `cargo --version`.
    pub cargo: Option<String>,
}

/// Where the rebuilds ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRecord {
    pub backend: SandboxBackend,
    /// The sandbox image's local tag, for the Docker backend.
    pub image: Option<String>,
    /// The image it was built from, and its registry digest when known (ADR-003).
    pub base_image: Option<String>,
    pub base_digest: Option<String>,
    /// The image agents that run inside the sandbox used (the sandbox image plus their CLI),
    /// and the hosts its egress proxy allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress_hosts: Vec<String>,
}

/// The crate under analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInfo {
    pub crate_name: String,
    pub path: PathBuf,
    /// The target's git commit, if it is in a git repository.
    pub git_commit: Option<String>,
}

/// The contents of `run.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunManifest {
    pub schema_version: u32,
    pub run_id: RunId,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    pub molde_version: String,
    pub toolchain: Toolchain,
    pub target: TargetInfo,
    /// The configuration the run used, including the seed and blindness level.
    pub config: Config,
    /// Where the rebuilds ran; `None` before any.
    #[serde(default)]
    pub sandbox: Option<SandboxRecord>,
    pub rebuilds: Vec<RebuildRecord>,
}

/// Why `run.json` could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid run manifest")]
    Json(#[from] serde_json::Error),
    #[error("run manifest has no schema_version")]
    MissingSchemaVersion,
    #[error(
        "run manifest schema version {found} is not supported (this molde reads version {RUN_SCHEMA_VERSION})"
    )]
    UnsupportedSchemaVersion { found: u64 },
}

impl RunManifest {
    /// A manifest for a run that starts now, with no rebuilds yet.
    pub fn new(started_at: OffsetDateTime, target: TargetInfo, config: Config) -> Self {
        Self {
            schema_version: RUN_SCHEMA_VERSION,
            run_id: RunId::from_time(started_at),
            started_at,
            molde_version: env!("CARGO_PKG_VERSION").to_owned(),
            toolchain: Toolchain::default(),
            target,
            config,
            sandbox: None,
            rebuilds: Vec::new(),
        }
    }

    /// Total known cost of the rebuilds, in US dollars. Rebuilds with unknown cost count as zero.
    pub fn total_cost_usd(&self) -> f64 {
        self.rebuilds.iter().filter_map(|r| r.cost_usd).sum()
    }

    /// Rebuilds that compiled and passed every visible test.
    pub fn successful_rebuilds(&self) -> impl Iterator<Item = &RebuildRecord> {
        self.rebuilds.iter().filter(|r| r.status.is_success())
    }

    pub fn to_json(&self) -> Result<String, RunError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Parses `run.json`, rejecting schema versions this build does not know.
    pub fn from_json(text: &str) -> Result<Self, RunError> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let version = value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .ok_or(RunError::MissingSchemaVersion)?;
        if version != u64::from(RUN_SCHEMA_VERSION) {
            return Err(RunError::UnsupportedSchemaVersion { found: version });
        }
        Ok(serde_json::from_value(value)?)
    }

    pub fn read(path: &Path) -> Result<Self, RunError> {
        let text = std::fs::read_to_string(path).map_err(|source| RunError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Writes the manifest, creating parent directories as needed.
    pub fn write(&self, path: &Path) -> Result<(), RunError> {
        let write_err = |source| RunError::Write {
            path: path.to_owned(),
            source,
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(write_err)?;
        }
        let mut text = self.to_json()?;
        text.push('\n');
        std::fs::write(path, text).map_err(write_err)
    }
}

/// Paths inside a run directory, `<target>/.molde/runs/<run-id>/` (SPEC.md §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLayout {
    root: PathBuf,
}

impl RunLayout {
    pub fn new(target_root: &Path, run_id: &RunId) -> Self {
        Self {
            root: target_root.join(RUNS_DIR).join(run_id.as_str()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn run_json(&self) -> PathBuf {
        self.root.join("run.json")
    }

    /// The blank crate given to agents.
    pub fn blank(&self) -> PathBuf {
        self.root.join("blank")
    }

    /// The target crate as it was extracted, for the harness. Never copied into a rebuild sandbox.
    pub fn original(&self) -> PathBuf {
        self.root.join("original")
    }

    /// Hidden tests. Never copied into a sandbox.
    pub fn hidden_tests(&self) -> PathBuf {
        self.root.join("hidden_tests")
    }

    pub fn rebuilds(&self) -> PathBuf {
        self.root.join("rebuilds")
    }

    /// One rebuild's source, as its agent left it, with its outcome in [`REBUILD_RECORD`].
    pub fn rebuild(&self, id: RebuildId) -> PathBuf {
        self.rebuilds().join(id.to_string())
    }

    /// What extraction selected, changed and split.
    pub fn extract_json(&self) -> PathBuf {
        self.root.join("extract.json")
    }

    /// The blank crate's dependencies, vendored for the Docker sandbox.
    pub fn vendor(&self) -> PathBuf {
        self.root.join("vendor")
    }

    pub fn harness(&self) -> PathBuf {
        self.root.join("harness")
    }

    /// `calibration.json`: what `molde calibrate` found.
    pub fn calibration_json(&self) -> PathBuf {
        self.root.join("calibration.json")
    }

    /// The calibration's mutant crate and harness.
    pub fn calibration(&self) -> PathBuf {
        self.root.join("calibration")
    }

    /// What the harness observed, pair by pair.
    pub fn diff_json(&self) -> PathBuf {
        self.root.join("diff.json")
    }

    pub fn divergences(&self) -> PathBuf {
        self.root.join("divergences.jsonl")
    }

    /// What the original and every rebuild do on each divergent input.
    pub fn evaluations(&self) -> PathBuf {
        self.root.join("evaluations.jsonl")
    }

    /// `overfit.json`: which rebuilds overfit which targets (`molde classify`).
    pub fn overfit_json(&self) -> PathBuf {
        self.root.join("overfit.json")
    }

    /// Each rebuild with its hidden tests put back, as the overfit check ran it.
    pub fn overfit(&self) -> PathBuf {
        self.root.join("overfit")
    }

    /// `gaps.json`: the divergent inputs, classified and clustered (`molde classify`).
    pub fn gaps(&self) -> PathBuf {
        self.root.join("gaps.json")
    }

    pub fn proposals(&self) -> PathBuf {
        self.root.join("proposals")
    }

    /// `proposals.json`: a test for each gap, and the kill-check's verdict (`molde propose`).
    pub fn proposals_json(&self) -> PathBuf {
        self.proposals().join("proposals.json")
    }

    pub fn report_md(&self) -> PathBuf {
        self.root.join("report.md")
    }

    pub fn report_json(&self) -> PathBuf {
        self.root.join("report.json")
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn manifest() -> RunManifest {
        let mut m = RunManifest::new(
            datetime!(2026-12-13 02:50:00 +01:00),
            TargetInfo {
                crate_name: "stats".to_owned(),
                path: PathBuf::from("fixtures/stats"),
                git_commit: None,
            },
            Config::default(),
        );
        m.toolchain.rustc = Some("rustc 1.100.0".to_owned());
        m.rebuilds = vec![
            RebuildRecord {
                id: RebuildId::new(0).unwrap(),
                agent: AgentSpec::Mock,
                status: RebuildStatus::PassedVisible,
                turns: 3,
                tokens: Some(TokenUsage {
                    input: 1000,
                    output: 200,
                }),
                cost_usd: Some(0.25),
                wall_secs: 12.5,
            },
            RebuildRecord {
                id: RebuildId::new(1).unwrap(),
                agent: AgentSpec::ClaudeCode,
                status: RebuildStatus::BudgetExhausted,
                turns: 30,
                tokens: None,
                cost_usd: None,
                wall_secs: 900.0,
            },
        ];
        m
    }

    #[test]
    fn run_id_is_the_utc_start_time() {
        let id = RunId::from_time(datetime!(2026-12-13 02:50:00 +01:00));
        assert_eq!(id.as_str(), "2026-12-13T01-50-00Z");
        assert_eq!(id.as_str().parse::<RunId>().unwrap(), id);
    }

    #[test]
    fn invalid_run_ids_are_rejected() {
        for bad in [
            "",
            "latest",
            "2026-12-13T01:50:00Z",
            "2026-13-13T01-50-00Z",
            "../x",
        ] {
            assert_eq!(bad.parse::<RunId>(), Err(IdError::Run(bad.to_owned())));
        }
    }

    #[test]
    fn rebuild_ids_are_two_digits() {
        assert_eq!(RebuildId::new(0).unwrap().to_string(), "r00");
        assert_eq!(RebuildId::new(7).unwrap().to_string(), "r07");
        assert_eq!(RebuildId::new(99).unwrap().to_string(), "r99");
        assert_eq!(RebuildId::new(MAX_REBUILDS), None);
        assert_eq!("r42".parse::<RebuildId>().unwrap().index(), 42);
        for bad in ["r1", "r100", "42", "R42", "r+1", "r-1", ""] {
            assert!(bad.parse::<RebuildId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn manifest_round_trips_through_json() {
        let m = manifest();
        assert_eq!(RunManifest::from_json(&m.to_json().unwrap()).unwrap(), m);
    }

    #[test]
    fn manifest_json_uses_readable_names() {
        let json: serde_json::Value = serde_json::from_str(&manifest().to_json().unwrap()).unwrap();
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["run_id"], "2026-12-13T01-50-00Z");
        assert_eq!(json["started_at"], "2026-12-13T02:50:00+01:00");
        assert_eq!(json["rebuilds"][0]["id"], "r00");
        assert_eq!(json["rebuilds"][0]["agent"], "mock");
        assert_eq!(json["rebuilds"][1]["status"], "budget_exhausted");
        assert_eq!(json["config"]["classify"]["consensus_k"], "auto");
        assert_eq!(json["config"]["rebuild"]["blindness"], "L0");
    }

    #[test]
    fn unknown_schema_versions_are_rejected() {
        let mut json: serde_json::Value =
            serde_json::from_str(&manifest().to_json().unwrap()).unwrap();
        json["schema_version"] = 2.into();
        assert!(matches!(
            RunManifest::from_json(&json.to_string()),
            Err(RunError::UnsupportedSchemaVersion { found: 2 })
        ));
        assert!(matches!(
            RunManifest::from_json("{}"),
            Err(RunError::MissingSchemaVersion)
        ));
    }

    #[test]
    fn cost_and_successes() {
        let m = manifest();
        assert_eq!(m.total_cost_usd(), 0.25);
        let ids: Vec<_> = m.successful_rebuilds().map(|r| r.id.to_string()).collect();
        assert_eq!(ids, ["r00"]);
    }

    #[test]
    fn manifest_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest();
        let layout = RunLayout::new(dir.path(), &m.run_id);
        m.write(&layout.run_json()).unwrap();
        assert_eq!(RunManifest::read(&layout.run_json()).unwrap(), m);
    }

    #[test]
    fn layout_follows_the_spec() {
        let id: RunId = "2026-12-13T01-50-00Z".parse().unwrap();
        let layout = RunLayout::new(Path::new("/t"), &id);
        let root = Path::new("/t/.molde/runs/2026-12-13T01-50-00Z");
        assert_eq!(layout.root(), root);
        assert_eq!(layout.run_json(), root.join("run.json"));
        assert_eq!(layout.blank(), root.join("blank"));
        assert_eq!(layout.hidden_tests(), root.join("hidden_tests"));
        assert_eq!(
            layout.rebuild(RebuildId::new(3).unwrap()),
            root.join("rebuilds/r03")
        );
        assert_eq!(layout.harness(), root.join("harness"));
        assert_eq!(layout.divergences(), root.join("divergences.jsonl"));
        assert_eq!(layout.gaps(), root.join("gaps.json"));
        assert_eq!(layout.proposals(), root.join("proposals"));
        assert_eq!(layout.report_md(), root.join("report.md"));
        assert_eq!(layout.report_json(), root.join("report.json"));
    }
}
