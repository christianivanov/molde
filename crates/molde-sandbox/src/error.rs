use std::io;
use std::path::PathBuf;

/// Why a sandbox could not be prepared or used.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("cannot run `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("the Docker daemon is not reachable; start it and retry ({detail})")]
    DockerUnavailable { detail: String },
    #[error("`{command}` failed: {detail}")]
    Command { command: String, detail: String },
    #[error("`{command}` did not finish within {secs} s")]
    CommandTimeout { command: String, secs: u64 },
    #[error("cannot read the Rust version from `{0}`")]
    RustVersion(String),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot read an archive from the sandbox: {0}")]
    Archive(#[source] io::Error),
    #[error("`{0}` is not a relative path inside the workspace")]
    BadPath(String),
    #[error("`{0}` is not a valid environment variable name")]
    BadEnvName(String),
    #[error("no command to run")]
    EmptyCommand,
    #[error("`{0}` is not a regular file")]
    NotAFile(String),
    #[error("the sandbox produced more than {limit} bytes in `{what}`")]
    TooLarge { what: String, limit: u64 },
    #[error("{0} exists and is not empty")]
    NotEmpty(PathBuf),
    #[error("`{0}` is not a host name an egress proxy can allow")]
    BadHost(String),
    #[error("cannot read the output of `cargo vendor`: {0}")]
    VendorConfig(String),
}

pub(crate) fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> SandboxError {
    let path = path.into();
    move |source| SandboxError::Io { path, source }
}
