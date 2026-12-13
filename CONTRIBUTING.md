# Contributing to molde

molde is experimental. The design lives in [SPEC.md](SPEC.md); read it before you start.

## How work is organized

- Work follows the task list in [SPEC.md §12](SPEC.md#12-milestones-and-tasks-work-strictly-in-order-one-task--one-pr),
  strictly in order. **One task = one commit on `main`**, with the task id in the message (for example
  `T1.2: blanking and helper removal`). Outside contributions go through a pull request.
- If the spec is ambiguous or something in it turns out to be infeasible, do not guess. Write the question down in
  [docs/OPEN_QUESTIONS.md](docs/OPEN_QUESTIONS.md) and raise it in the PR.
- Significant design choices get an ADR in [docs/adr/](docs/adr/).

## Rules

- **Every task ships with tests.** Use `MockAgent` and the crates in [fixtures/](fixtures/).
- **CI never calls an LLM or the network.** Anything that needs a real agent stays out of `cargo test`.
- **No `unwrap()` or `expect()`** outside tests and the CLI's top level. Clippy enforces this.
- **Typed errors** (`thiserror`) in library crates. `anyhow` only in `molde-cli`.
- **Never write to the user's target crate** except through `molde propose --apply`.
- **Never copy `hidden_tests/` or the original source into a sandbox.** There must be a test that asserts this.
- **Prompts live in versioned files**, not inline strings.
- No `unsafe` (denied workspace-wide). If a crate really needs it, justify it in an ADR.

## Before you open a PR

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs the same checks on Linux and macOS.

## Layout

```
crates/
  molde-cli/       binary `molde`
  molde-core/      config, domain types, run model, errors
  molde-extract/   blank crate, test split, obfuscation
  molde-sandbox/   isolated workspaces
  molde-agent/     AgentBackend + mock, Claude Code and API agents
  molde-diff/      differential harness
  molde-classify/  gap clustering and classification
  molde-propose/   proposed tests + kill-check
  molde-report/    JSON, Markdown, terminal output
fixtures/          crates with planted gaps and pre-written rebuilds
docs/adr/          architecture decision records
```

`fixtures/` is excluded from the Cargo workspace: each fixture is a standalone crate, as a user's target would be.

## License

By contributing you agree that your contributions are licensed under the [Apache License 2.0](LICENSE).
