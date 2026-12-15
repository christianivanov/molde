//! `molde rebuild`: N independent rebuilds of the latest run's blank crate (SPEC.md §5.2, §5.3).

use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use molde_agent::{API_HOST, AgentBackend, RebuildTask, agent_for, claude_code_image};
use molde_core::config::{AgentSpec, MAX_REBUILDS, SandboxBackend};
use molde_core::run::{REBUILD_RECORD, RebuildId, RebuildRecord, SandboxRecord};
use molde_extract::ExtractReport;
use molde_sandbox::{
    Docker, EgressProxy, Limits, Network, Sandbox, SandboxImage, SandboxSpec, VendorVolume,
    host_rust_version, vendor_dependencies,
};

use crate::runs::{load_config, open_run};

pub struct Options {
    pub n: Option<u32>,
    pub run: Option<String>,
    pub allow_unsandboxed: bool,
}

/// How sandboxes are made for this run.
enum Maker {
    Docker {
        docker: Docker,
        image: SandboxImage,
        vendor: VendorVolume,
        /// For agents that run inside the sandbox: their image and the proxy to their API.
        inside: Option<Box<(SandboxImage, EgressProxy)>>,
    },
    Local,
}

pub fn rebuild(options: &Options) -> anyhow::Result<()> {
    let (_, root) = load_config()?;
    let (layout, mut manifest) = open_run(&root, options.run.as_deref())?;
    if !manifest.rebuilds.is_empty() {
        bail!(
            "run {} already has {} rebuilds; run `molde extract` for a new run",
            manifest.run_id,
            manifest.rebuilds.len()
        );
    }
    // The run's own configuration, as extraction used it.
    let config = manifest.config.clone();
    let n = options.n.unwrap_or(config.rebuild.n);
    if n == 0 || n > MAX_REBUILDS {
        bail!("the number of rebuilds must be between 1 and {MAX_REBUILDS}, not {n}");
    }
    let agents = &config.rebuild.agents;
    if agents.is_empty() {
        bail!("rebuild.agents is empty");
    }
    let report: ExtractReport = serde_json::from_str(
        &std::fs::read_to_string(layout.extract_json()).context("cannot read extract.json")?,
    )
    .context("cannot parse extract.json")?;
    if report.renames.is_some() && agents.contains(&AgentSpec::Mock) {
        bail!(
            "the mock agent's rebuilds use the crate's own names; set rebuild.obfuscate = \"off\""
        );
    }

    // ADR-003: without isolation, only the mock agent runs unless the user insists.
    if config.sandbox.backend == SandboxBackend::None
        && agents.iter().any(|a| *a != AgentSpec::Mock)
        && !options.allow_unsandboxed
    {
        bail!(
            "sandbox backend \"none\" runs agents on this machine without isolation; \
             pass --allow-unsandboxed to do it anyway"
        );
    }
    let claude_code = agents.contains(&AgentSpec::ClaudeCode);
    if claude_code && config.sandbox.backend != SandboxBackend::Docker {
        bail!(
            "the claude-code agent runs inside a docker sandbox, with network only to its API; \
             set sandbox.backend = \"docker\""
        );
    }
    let backends: Vec<Box<dyn AgentBackend>> = agents
        .iter()
        .map(|spec| agent_for(spec, &manifest.target.path))
        .collect::<Result<_, _>>()?;

    let (maker, record) = match config.sandbox.backend {
        SandboxBackend::Docker => {
            let docker = Docker::new();
            docker.check()?;
            let image = SandboxImage::ensure(&docker, &host_rust_version()?)?;
            // Writes the blank crate's Cargo.lock if it has none, before any copy of it.
            let deps = vendor_dependencies(&layout.blank(), &layout.vendor())?;
            let vendor = VendorVolume::create(&docker, &image, &deps)?;
            let inside = if claude_code {
                let agent_image = claude_code_image(&docker, &image)
                    .context("cannot build the Claude Code image")?;
                let proxy = EgressProxy::start(&docker, &[API_HOST])
                    .context("cannot start the egress proxy")?;
                Some(Box::new((agent_image, proxy)))
            } else {
                None
            };
            let record = SandboxRecord {
                backend: SandboxBackend::Docker,
                image: Some(image.tag.clone()),
                base_image: Some(image.base.clone()),
                base_digest: image.base_digest.clone(),
                agent_image: inside.as_deref().map(|(i, _)| i.tag.clone()),
                egress_hosts: inside
                    .as_deref()
                    .map(|(_, p)| p.hosts().to_vec())
                    .unwrap_or_default(),
            };
            (
                Maker::Docker {
                    docker,
                    image,
                    vendor,
                    inside,
                },
                record,
            )
        }
        SandboxBackend::None => {
            eprintln!(
                "warning: sandbox backend \"none\": rebuilds run on this machine, without isolation"
            );
            let record = SandboxRecord {
                backend: SandboxBackend::None,
                image: None,
                base_image: None,
                base_digest: None,
                agent_image: None,
                egress_hosts: Vec::new(),
            };
            (Maker::Local, record)
        }
        SandboxBackend::Bwrap => bail!("the bwrap sandbox backend is not implemented yet"),
    };
    manifest.sandbox = Some(record);

    let wall = Duration::from_secs(config.rebuild.max_wall_secs);
    let mut passed = 0;
    for index in 0..n {
        let id = RebuildId::new(index).context("too many rebuilds")?;
        let slot = index as usize % agents.len();
        let (spec, agent) = (&agents[slot], &backends[slot]);
        let task = RebuildTask::new(id, &config.rebuild);
        let start = Instant::now();
        let mut sandbox = match &maker {
            Maker::Docker {
                docker,
                image,
                vendor,
                inside,
            } => {
                let (image, network) = match inside.as_deref() {
                    Some((agent_image, proxy)) if *spec == AgentSpec::ClaudeCode => {
                        (agent_image, Network::Egress(proxy))
                    }
                    _ => (image, Network::None),
                };
                let spec = SandboxSpec {
                    image,
                    vendor: Some(vendor),
                    network,
                    limits: Limits::default(),
                    wall,
                };
                Sandbox::docker(docker, &spec, &layout.blank())?
            }
            Maker::Local => Sandbox::local(&layout.blank(), Limits::default(), wall)?,
        };
        let outcome = agent
            .rebuild(&task, &mut sandbox)
            .with_context(|| format!("rebuild {id} ({spec})"))?;
        let dest = layout.rebuild(id);
        sandbox.export(&dest)?;
        drop(sandbox);
        let wall_secs = start.elapsed().as_secs_f64();

        let record = RebuildRecord {
            id,
            agent: spec.clone(),
            status: outcome.status,
            turns: outcome.turns,
            tokens: outcome.tokens,
            cost_usd: outcome.cost_usd,
            wall_secs,
        };
        let mut detail = serde_json::to_value(&record)?;
        if let Some(object) = detail.as_object_mut() {
            object.insert("summary".into(), outcome.summary.clone().into());
        }
        std::fs::write(
            dest.join(REBUILD_RECORD),
            serde_json::to_string_pretty(&detail)? + "\n",
        )?;
        manifest.rebuilds.push(record);
        manifest.write(&layout.run_json())?;

        if outcome.status.is_success() {
            passed += 1;
        }
        let status = serde_json::to_value(outcome.status)?;
        println!(
            "{id} {spec}: {} ({wall_secs:.1} s)",
            status.as_str().unwrap_or_default()
        );
    }
    println!(
        "{passed} of {n} rebuilds pass the visible tests; sources in {}",
        layout.rebuilds().display()
    );
    Ok(())
}
