//! The egress proxy of a rebuild sandbox whose agent runs inside it (ADR-003, "`ClaudeCodeAgent`").
//!
//! The sandbox sits on an internal Docker network, with no route out and no DNS for outside
//! names. The proxy is a second container on that network and on Docker's default bridge. It
//! allows `CONNECT` to port 443 of a fixed list of hosts and refuses everything else, so the
//! agent can reach its API and nothing more. The proxy is [tinyproxy](https://tinyproxy.github.io/)
//! on Alpine, run unprivileged with a read-only root filesystem.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::SandboxError;
use crate::docker::{self, CLI_TIMEOUT, Docker};
use crate::image::build_if_missing;

/// The proxy's name on the internal network.
pub const PROXY_HOST: &str = "molde-proxy";
/// The port it listens on.
pub const PROXY_PORT: u16 = 8888;

/// The proxy's base image.
const PROXY_BASE: &str = "alpine:3.21";

/// The proxy image. Its arguments are the regular expressions of the allowed hosts, which the
/// entry point writes into tinyproxy's filter file on `/tmp` (the root filesystem is read-only).
const PROXY_DOCKERFILE: &str = r#"FROM {base}
RUN apk add --no-cache tinyproxy \
 && printf '%s\n' \
    'Port 8888' 'Listen 0.0.0.0' 'Timeout 900' 'MaxClients 64' 'LogLevel Connect' \
    'FilterDefaultDeny Yes' 'Filter "/tmp/allow"' 'FilterType ere' 'ConnectPort 443' \
    'DisableViaHeader Yes' > /etc/tinyproxy/tinyproxy.conf \
 && printf '%s\n' '#!/bin/sh' 'printf "%s\n" "$@" > /tmp/allow' \
    'exec tinyproxy -d -c /etc/tinyproxy/tinyproxy.conf' > /usr/local/bin/molde-proxy \
 && chmod 755 /usr/local/bin/molde-proxy
USER nobody
ENTRYPOINT ["/usr/local/bin/molde-proxy"]
LABEL molde.sandbox=1
"#;

/// An internal network and the proxy that is its only way out. Both are removed on drop.
#[derive(Debug)]
pub struct EgressProxy {
    docker: Docker,
    network: String,
    container: Option<String>,
    hosts: Vec<String>,
    image: String,
}

impl EgressProxy {
    /// Starts a proxy that allows only `hosts` (exact names such as `api.anthropic.com`, port
    /// 443), on a new internal network. Building its image the first time needs network.
    pub fn start(docker: &Docker, hosts: &[&str]) -> Result<Self, SandboxError> {
        if hosts.is_empty() {
            return Err(SandboxError::BadHost(String::new()));
        }
        if let Some(bad) = hosts.iter().find(|h| !valid_host(h)) {
            return Err(SandboxError::BadHost((*bad).to_owned()));
        }
        let dockerfile = PROXY_DOCKERFILE.replace("{base}", PROXY_BASE);
        let image = build_if_missing(docker, "molde-egress", &dockerfile)?;

        let name = unique_name();
        docker.output(
            &[
                "network",
                "create",
                "--internal",
                "--label",
                "molde.sandbox=1",
                name.as_str(),
            ],
            CLI_TIMEOUT,
        )?;
        // From here on, drop removes what exists.
        let mut proxy = Self {
            docker: docker.clone(),
            network: name,
            container: None,
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            image,
        };
        let mut args: Vec<String> = [
            "create",
            "--label",
            "molde.sandbox=1",
            "--network",
            "bridge",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,noexec,size=1048576",
            "--memory=134217728",
            "--memory-swap=134217728",
            "--pids-limit=64",
            "--cpus=0.5",
        ]
        .map(String::from)
        .into();
        args.push(proxy.image.clone());
        args.extend(proxy.hosts.iter().map(|h| host_pattern(h)));
        proxy.container = Some(docker.output(&args, CLI_TIMEOUT)?);
        let container = proxy.container.as_deref().unwrap_or_default();
        docker.output(
            &[
                "network",
                "connect",
                "--alias",
                PROXY_HOST,
                proxy.network.as_str(),
                container,
            ],
            CLI_TIMEOUT,
        )?;
        docker.output(&["start", container], CLI_TIMEOUT)?;
        Ok(proxy)
    }

    /// The internal network a sandbox joins.
    pub fn network(&self) -> &str {
        &self.network
    }

    /// The proxy's URL, for `HTTPS_PROXY` inside the network.
    pub fn url(&self) -> String {
        format!("http://{PROXY_HOST}:{PROXY_PORT}")
    }

    /// The hosts it lets through.
    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    /// The proxy image's tag.
    pub fn image(&self) -> &str {
        &self.image
    }

    /// The proxy's log: one line per request, allowed or refused.
    pub fn log(&self) -> Result<String, SandboxError> {
        let Some(container) = &self.container else {
            return Ok(String::new());
        };
        let (done, stdout) = docker::run(
            self.docker.command(&["logs", container.as_str()]),
            None,
            |out| docker::capture(out, 1 << 20),
            CLI_TIMEOUT,
        )?;
        done.success("docker logs")?;
        Ok(format!("{}{}", stdout.text(), done.stderr.text()))
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        if let Some(container) = &self.container {
            let args = ["rm", "--force", container.as_str()];
            let _ = docker::run(self.docker.command(&args), None, |_| (), CLI_TIMEOUT);
        }
        let args = ["network", "rm", self.network.as_str()];
        let _ = docker::run(self.docker.command(&args), None, |_| (), CLI_TIMEOUT);
    }
}

/// A host name of letters, digits, dots and hyphens.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// The filter line that matches exactly `host`.
fn host_pattern(host: &str) -> String {
    format!("^{}$", host.replace('.', "\\."))
}

/// A network name no other run uses.
fn unique_name() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .subsec_nanos();
    format!(
        "molde-egress-{}-{nanos:08x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_matched_exactly() {
        assert_eq!(host_pattern("api.anthropic.com"), "^api\\.anthropic\\.com$");
        assert!(valid_host("api.anthropic.com"));
        for bad in ["", ".com", "a.", "-a", "a b", "a/b", "*.example.com", "a$"] {
            assert!(!valid_host(bad), "{bad}");
        }
        assert_ne!(unique_name(), unique_name());
    }

    #[test]
    fn the_proxy_allows_only_tls_to_the_listed_hosts() {
        let text = PROXY_DOCKERFILE.replace("{base}", PROXY_BASE);
        assert!(text.starts_with("FROM alpine:"));
        for line in [
            "'FilterDefaultDeny Yes'",
            "'ConnectPort 443'",
            "'Filter \"/tmp/allow\"'",
            "USER nobody",
        ] {
            assert!(text.contains(line), "missing {line}");
        }
    }
}
