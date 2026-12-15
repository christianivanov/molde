//! Isolated workspaces for rebuilds: no network, resource limits, no access to hidden tests
//! (SPEC.md §5.2, ADR-003).
//!
//! The `docker` backend:
//!
//! - [`SandboxImage`] builds the image: the official Rust image at the host's version, with an
//!   unprivileged user. The toolchain comes from the image, not the host.
//! - [`vendor_dependencies`] runs `cargo vendor` on the host and [`VendorVolume`] puts the result
//!   in a Docker volume, mounted read-only into every sandbox of a run, so builds work offline.
//! - [`Sandbox`] is one container: a fresh copy of the blank crate in `/work`, no network, no
//!   capabilities, a read-only root filesystem, CPU, memory and process limits, a timeout per
//!   command and a wall-clock budget for the whole sandbox.
//! - [`EgressProxy`] is the exception to "no network": for an agent that runs inside its
//!   sandbox, an internal network whose only way out is a proxy that allows its API host.
//!   [`SandboxImage::derive`] adds the agent's CLI to the image.
//!
//! The `none` backend, [`Sandbox::local`], runs commands on the host in a temporary copy, with
//! a reduced environment and the same timeouts, but no isolation. It is for developing molde
//! and for the mock agent.
//!
//! Nothing from the host is mounted: files go in and out as tar streams through `docker cp`, so
//! a sandbox sees exactly what molde copies into it (the blank crate, never the original source
//! or the hidden tests) and works with any Docker host, including the VMs that Docker Desktop
//! and colima run on macOS. What comes out was written by an agent and is unpacked defensively.

mod archive;
mod container;
mod docker;
mod egress;
mod error;
mod image;
mod local;
mod sandbox;
mod vendor;

pub use archive::{Unpacked, workspace_path};
pub use docker::{Captured, Docker};
pub use egress::{EgressProxy, PROXY_HOST, PROXY_PORT};
pub use error::SandboxError;
pub use image::{
    CARGO_HOME, SANDBOX_USER, SandboxImage, TARGET_DIR, VENDOR_DIR, WORKSPACE, host_rust_version,
};
pub use sandbox::{ExecOutput, ExecStatus, Limits, Network, Sandbox, SandboxSpec};
pub use vendor::{VendorVolume, VendoredDeps, vendor_dependencies};
