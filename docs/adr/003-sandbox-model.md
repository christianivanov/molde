# ADR-003: Sandbox model

- **Status:** accepted. The Claude Code part depends on facts to verify in T2.3 (see "To verify").
- **Date:** 2026-12-13
- **Spec:** §5.2, §5.3, §15. Resolves [OPEN_QUESTIONS](../OPEN_QUESTIONS.md) Q8 and Q9.

## Context

molde runs two kinds of untrusted activity:

- **Agents**, which read the blank crate, write code and run `cargo`. They must not see the original source, the
  hidden tests, the git history, other rebuilds or the host's secrets. Otherwise the measurement is contaminated: a
  rebuild that has seen the original is not an independent sample.
- **Code written by agents**, which molde compiles and runs: `build.rs` scripts, tests, and the rebuild itself inside
  the differential harness. It can do anything code can do: loop forever, exhaust memory, fork, read files, open
  sockets.

The spec says `--network none` and "no host env vars or secrets". Three facts complicate this:

1. **An agent needs network.** An LLM agent has to reach its API, with a credential
   ([Q9](../OPEN_QUESTIONS.md)).
2. **The harness runs untrusted code too.** It links every rebuild into one binary and executes it, and it needs the
   original source to do so ([Q8](../OPEN_QUESTIONS.md)).
3. **The host toolchain cannot be mounted on macOS.** §5.2 says "read-only mount of the toolchain", but on macOS
   Docker runs containers in a Linux VM, and the host's `rustc` is a macOS binary.

## Decision

### Two kinds of sandbox

| | Rebuild sandbox | Execution sandbox |
|---|---|---|
| Used for | An agent producing one rebuild | Running the hidden tests on rebuilds, the calibration, the differential harness, kill-checks |
| Contains | A fresh copy of `blank/` (read-write), vendored deps (read-only) | Original, rebuilds, harness, hidden tests, vendored deps |
| Network | Only what the agent needs to reach its API (see below) | **None** (`--network none`) |
| Agent inside | Yes, or the agent's commands | **Never** |

The invariant from §15 becomes precise: the original source and `hidden_tests/` never enter a **rebuild** sandbox.
They do enter the execution sandbox, which is safe because no agent runs there and it has no network.

### Agents: credentials stay out of reach where possible

- **`ApiAgent`: the loop runs on the host, the tools run in the sandbox.** molde holds the API key on the host and
  calls the LLM itself. Every tool call the model makes (read a file, write a file, run `cargo build`/`cargo test`) is
  executed by molde inside an **offline** rebuild sandbox (`docker exec` into a container started with
  `--network none`). The credential never enters the container, and the container never has network. This is the
  strongest isolation and the reference design.
- **`ClaudeCodeAgent`: the CLI runs inside the rebuild sandbox, with egress allowed only to the API.** Claude Code
  executes its own tools wherever it runs. On the host it would see the host filesystem, the user's Claude Code
  configuration and memory, and possibly the original source. So it runs inside the container instead:
  - The container sits on an internal Docker network with no route out.
  - An **egress proxy** (a second container, on both the internal network and the outside one) allows `CONNECT` only
    to the API host, and the agent container's `HTTPS_PROXY` points at it.
  - The credential is passed as a single environment variable, preferably a token dedicated to molde. It is visible
    to the agent and to code the agent runs (`build.rs`). Since the only reachable host is the API, what that code can
    do with it is limited to spending tokens, and the per-rebuild budget bounds that.

### Container hardening (both kinds)

- No network (execution sandbox), or internal network plus proxy (Claude Code rebuild sandbox).
- `--cap-drop ALL`, `--security-opt no-new-privileges`, a non-root user, read-only root filesystem, a `tmpfs` for
  `/tmp`, and only the workspace mounted writable.
- `--memory`, `--cpus` and `--pids-limit` (against fork bombs). Wall-clock deadlines are enforced from the host with
  `docker kill`, not trusted to the container.
- No host environment: Docker passes none unless asked, and molde passes only what is listed above.
- **Nothing writable is shared between rebuilds**, including `target/` directories and the Cargo cache. A shared
  writable directory would let one rebuild read another's output and break their independence. Each rebuild therefore
  compiles its dependencies from scratch. That costs time, and it is accepted for v0.1.

### Toolchain: from the image, not the host

The Rust toolchain comes from the **sandbox image**, an official `rust` image pinned to the same Rust version as the
host and identified by digest. This supersedes "read-only mount of the toolchain" in §5.2. The image digest and the
toolchain version are recorded in `run.json`. Dependencies are vendored on the host (`cargo vendor`, which needs
network, outside any sandbox) and mounted read-only, with a Cargo config that replaces crates.io with the vendor
directory.

### Amended in T2.1

Implementing the `docker` backend refined three points (details in
[OPEN_QUESTIONS](../OPEN_QUESTIONS.md), "Choices made in T2.1"):

- **No bind mounts at all.** The workspace is copied in and out as a tar stream (`docker cp`), and the vendored
  dependencies live in a Docker volume mounted read-only. Bind mounts depend on which host directories the Docker
  VM shares on macOS, and they are slow to build on.
- **Writable, but private:** besides the workspace, each container has its own `/target` and `CARGO_HOME`
  (anonymous volumes, removed with the container). Keeping build output out of the workspace means that exporting a
  rebuild never copies `target/`.
- **Deadlines.** Each command gets `timeout(1)` inside the container, with `docker kill` from the host as a backstop.
  The sandbox's wall-clock budget bounds every command, and the container restarts after each one, so no process
  outlives the command that started it.

### Built in T2.4 (`ApiAgent`)

As decided above: the loop runs in molde on the host, which holds the credential; every tool call runs in a rebuild
sandbox started with `--network none`, so no rebuild sandbox for `ApiAgent` needs the egress proxy. The model's tools
are molde's own (list, read, write and edit files, `cargo build`/`check`/`test`), and it may write only `.rs` files
under `src/`. Details in [OPEN_QUESTIONS](../OPEN_QUESTIONS.md), "Choices made in T2.4".

### Backends

- **`docker`** (default, Linux and macOS): as above.
- **`bwrap`** (Linux): the same two-sandbox model, with namespaces instead of containers. The execution sandbox uses
  `--unshare-net`. The Claude Code rebuild sandbox needs the proxy, which makes `bwrap` support for it a later task.
- **`none`**: no isolation, for developing molde. With `none`, molde refuses to run any agent other than `mock` unless
  the user passes an explicit `--allow-unsandboxed`, and it prints a warning on every run.

## Consequences

- **T2.1 must prove the invariants with tests**, not assume them. From inside a sandbox: the network is unreachable
  (execution sandbox), or only the API host is reachable (Claude Code rebuild sandbox); the original source,
  `hidden_tests/` and other rebuilds are absent; host environment variables are absent; a fork bomb and a memory hog
  are contained; a hang is killed at the deadline.
- **`ApiAgent` is the most isolated agent** and should be preferred for published benchmark runs (§12, T7.2).
- **Runs are slower** than sharing build caches would allow. If this dominates the cost (H5), the fix is a
  dependencies-only build layer prepared once per run and mounted read-only, which preserves independence.
- **Docker is required for real runs** on macOS and by default on Linux. `molde init` already checks for a running
  daemon.

## To verify in T2.3 (Claude Code)

The spec requires verifying the Claude Code CLI's behavior instead of assuming it. This ADR depends on:

1. The CLI honors `HTTPS_PROXY`.
2. Headless mode can be restricted to file edits plus `cargo` commands.
3. Which credential headless mode accepts in a container (an API key, or a token tied to a subscription), and how to
   pass it without writing it to the workspace.
4. Turn, token and cost reporting is available in headless output.

If (1) or (3) fails, the fallback is to run the CLI on the host with all built-in tools disabled, exposing only molde's
own tools (executed in an offline sandbox, as for `ApiAgent`). In that case its working directory and configuration
must also be isolated, so that no host context leaks into the agent. That change would amend this ADR.

## Alternatives considered

- **Agent on the host for every backend.** Simplest, but Claude Code's tools would act on the host, and both its
  configuration and the user's environment would leak into the agent's context. Rejected, except as the fallback
  above.
- **Full network inside the rebuild sandbox.** The agent could download the original crate from crates.io or read its
  repository, which defeats the measurement. Rejected.
- **One sandbox for everything.** Running the harness in the same container as an agent would put the original source
  and the hidden tests within the agent's reach. Rejected.
- **Mounting the host toolchain.** Impossible on macOS, and fragile on Linux (glibc, host paths). Rejected.
- **Shared Cargo build cache between rebuilds.** Faster, but a channel between supposedly independent rebuilds.
  Rejected for v0.1.
- **A ready-made allowlisting proxy** (Squid, tinyproxy, or an LLM egress gateway). Any proxy that can restrict
  `CONNECT` to one host fits the design. The choice of implementation is left to T2.3.
