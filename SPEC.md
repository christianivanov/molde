# molde — SPEC (v0.1)

> Provisional name. "Molde" (Spanish for *mold*): the tests are the mold, the code is what gets cast from it.
> Status: design approved for implementation, experimental.
> Language: Rust (stable). Target of v0.1: Rust library crates.

---

## 1. Thesis

Writing code is becoming cheap. Verifying it is not. The real source of truth of a system should be its
**executable specification** (tests, properties, contracts), and the code should be something you can regenerate.

No finite suite can fully determine a program. There are always infinitely many implementations that pass it.
So molde does **not** try to prove equivalence. It does something measurable instead:

> **Delete the implementation, let N independent AI agents rebuild it using only the tests, then hunt for
> behavioral differences between the original and each rebuild. Every difference is a behavior your tests
> do not pin down.**

Each AI rebuild works like a **semantic mutant**. A classic mutant is a small syntactic change. A rebuild is a
whole alternative implementation that passes your suite. So it reveals gaps that small mutations cannot.

molde outputs:

1. A **Spec Tightness index** per function, module and crate: how close your tests come to determining the behavior.
2. A list of **gaps**. Each one has a minimal counterexample, plus a **proposed test that is proven to close it**.
3. A classification of each gap: *ambiguity*, *surprise* (a possible bug in the original), *overfit* or *noise*.

### Non-goals (v0.1)

- Proving semantic equivalence. That is impossible in general, and molde only searches for counterexamples.
- UI and visual behavior.
- Non-functional properties: performance, memory, concurrency interleavings, side channels.
- `unsafe`/FFI-heavy crates, async APIs, macro-heavy crates, proc-macro crates.
- Stateful method sequences. Those come in v0.2 (see roadmap).

---

## 2. What makes it different (the innovative core)

| # | Idea | Why it matters |
|---|------|----------------|
| I1 | **Rebuilds as semantic mutants** | Measures how much the suite constrains the space of implementations, not just whether it detects small edits. |
| I2 | **Consensus / surprise detection** | If ≥k independent rebuilds **agree with each other** but the **original differs**, the original's behavior is either a hidden requirement or a **bug**. molde finds bugs without anyone writing an oracle. |
| I3 | **Ambiguity map** | Where the rebuilds disagree **among themselves**, the spec is ambiguous. This is a precise map of underspecification. |
| I4 | **Proposals with a kill-check** | Each proposed test must (a) pass on the original and (b) fail on ≥1 divergent rebuild. Only tests that "kill" something get emitted. There are no decorative tests. |
| I5 | **Self-calibration** | Before trusting results, the harness has to prove it works: original vs original ⇒ 0 divergences, and known-bad variants ⇒ detected. |
| I6 | **Contamination guard** | LLMs may *remember* popular crates. molde obfuscates identifiers and runs a memorization probe, and it flags contaminated results. |
| I7 | **Blindness levels** | The amount of context the agent sees is explicit and recorded (tests only / + docs / + README). This is a controlled experiment, not a vibe. |
| I8 | **Closed loop** | `run → gaps → propose → apply → run`. The tightness index should go up, and molde shows the curve. |

---

## 3. Core concepts and glossary

- **Target**: the crate under analysis (the original).
- **Blank crate**: the target with every selected function body replaced by `todo!()`. Signatures, type definitions,
  trait impls (signatures only) and **visible** tests are kept.
- **Visible tests**: tests the agent can see and run.
- **Hidden tests**: a seeded split of the target's tests that the agent never sees. They are used to detect overfitting.
- **Rebuild**: one agent's attempt to fill in the blank crate.
- **Successful rebuild**: compiles and passes 100% of the visible tests.
- **Divergence**: an input on which the original and a rebuild produce different observations.
- **Observation**: the return value, a panic (yes/no; message optional), or a timeout.
- **Gap**: a cluster of divergences on the same function with the same shape.
- **Budget**: the number of generated inputs per function (and time/token/$ limits for agents).

---

## 4. Architecture

Cargo workspace:

```
molde/
├── crates/
│   ├── molde-cli/        # binary `molde`, clap
│   ├── molde-core/       # config, domain types, run model, errors
│   ├── molde-extract/    # syn-based: select fns, blank bodies, split tests, obfuscate
│   ├── molde-sandbox/    # isolated workspaces, no network, resource limits
│   ├── molde-agent/      # AgentBackend trait + implementations (mock, claude-code, api)
│   ├── molde-diff/       # generates and runs the differential harness (proptest-based)
│   ├── molde-classify/   # clustering + ambiguity/surprise/overfit/noise
│   ├── molde-propose/    # gap → candidate test → kill-check
│   └── molde-report/     # JSON (canonical), Markdown, terminal summary
├── fixtures/             # small crates with PLANTED gaps + pre-written rebuilds
├── docs/adr/             # architecture decision records
└── SPEC.md
```

### 4.1 Pipeline

```
extract ──► rebuild ×N ──► diff ──► classify ──► propose ──► report
   │            │            │                       │
   │            │            └─ calibrate (self-test)│
   └─ probe (contamination)                          └─ apply (optional, writes patch)
```

All artifacts go in `.molde/runs/<run-id>/`:

```
.molde/runs/2026-12-13T01-50-00Z/
├── run.json             # config snapshot, seeds, versions, blindness level, costs
├── blank/               # the blank crate given to agents
├── hidden_tests/        # never copied into sandboxes
├── rebuilds/r00..rNN/   # each rebuild's source + agent transcript summary + cost
├── harness/             # generated differential crate
├── divergences.jsonl
├── gaps.json
├── proposals/           # candidate tests + kill-check results
└── report.md / report.json
```

Runs must be **reproducible from `run.json`**, given the rebuild sources (agents are non-deterministic, so rebuilds are
cached artifacts; everything after them is deterministic for a fixed seed).

---

## 5. Components in detail

### 5.1 molde-extract

Input: path to the target crate plus `molde.toml`.

Responsibilities:

1. Parse with `syn` (full) and select the **target functions**: `pub` free functions and inherent `pub fn` that do not take
   `self` in v0.1, filtered by include/exclude globs.
2. **Eligibility check** per function (v0.1). Every argument and the return type must be built from:
   primitives, `String`, `&str` (owned in the harness), `Vec<T>`, `Option<T>`, `Result<T, E>` where E is eligible,
   tuples, arrays, `HashMap/BTreeMap/HashSet/BTreeSet` of eligible types, and **user types whose definitions are fully
   public or that derive `serde::{Serialize, Deserialize}`**. Ineligible functions are still blanked (so the crate is a
   coherent exercise) but are reported as `skipped(reason)` in the diff.
3. **Blank**: replace the bodies of the selected functions, *and of private helper functions that only they use*,
   with `todo!()`. Keep type definitions, consts, trait definitions and trait impl signatures. Blank the trait impl bodies
   too. Delete private helper functions entirely (the agent must reinvent the internal structure).
4. **Strip** comments and doc comments according to the blindness level (see §7).
5. **Test split**: collect the test functions (`#[test]` in `#[cfg(test)]` modules, `tests/*.rs`, doctests as a separate
   group). Split them visible/hidden with ratio `hidden_ratio` (default 0.2) and a fixed `seed`, splitting by test function.
   Hidden tests go to `hidden_tests/` and never enter a sandbox.
6. **Obfuscation** (optional, default on for third-party crates): rename the crate, modules and private identifiers
   consistently. Public items get renamed consistently in both the source and the visible tests. Keep a rename map in the run dir.

Output: the `blank/` crate, `hidden_tests/`, `extract.json` (targets, eligibility, rename map).

Acceptance: `cargo check` passes on `blank/` (with `todo!()` everywhere), and visible tests compile.

### 5.2 molde-sandbox

- Each rebuild runs in a fresh copy of `blank/` inside an isolated environment.
- Backends:
  - `docker` (default, works on macOS and Linux): `--network none`, CPU/memory limits, read-only mount of the toolchain,
    writable workspace only.
  - `bwrap` (Linux, optional).
  - `none` (local dev only, prints a loud warning).
- No access to: the original source, `hidden_tests/`, the git history, the internet, or host env vars or secrets.
- A dependency vendor dir is pre-populated (`cargo vendor` of the blank crate's deps) so builds work offline.
- Wall-clock timeout per rebuild, and `cargo test` timeout per iteration.

### 5.3 molde-agent

```rust
pub trait AgentBackend {
    fn name(&self) -> &str;
    fn rebuild(&self, task: &RebuildTask, sandbox: &mut Sandbox) -> Result<RebuildOutcome>;
}
```

- `RebuildTask`: blindness level, instructions, budget (max turns, max tokens, max $, max wall time).
- `RebuildOutcome`: status (`passed_visible` | `failed_visible` | `did_not_compile` | `budget_exhausted` | `timeout`),
  turns, tokens, estimated cost, a short transcript summary.
- Implementations:
  - `MockAgent`: copies a pre-written rebuild from `fixtures/<crate>/rebuilds/<id>/`. **All molde tests use this.
    No LLM calls in CI.**
  - `ClaudeCodeAgent`: runs the Claude Code CLI in headless mode inside the sandbox, with only file-edit and
    `cargo build/test` allowed. Verify the exact CLI flags in its task, and do not assume them.
  - `ApiAgent`: a minimal loop of its own against an LLM API (Anthropic first, OpenAI-compatible second):
    send files + test output, receive edits, run `cargo test`, repeat until it passes or the budget runs out.
- **Independence**: N rebuilds must be independent. Use different seeds or temperatures, and no shared context between
  rebuilds. Optionally use different models per rebuild (`agents = ["claude-code", "api:other-model"]`) to increase diversity.
- Base instructions to the agent (stored in `molde-agent/prompts/rebuild.md`, versioned): *implement the blanked
  functions so that all tests pass; do not hardcode test inputs; do not modify tests, signatures or types; write the
  most natural, general implementation.*

### 5.4 molde-diff

Generates a **harness crate** in `harness/` that depends on the original and on every successful rebuild through Cargo
dependency renames:

```toml
[dependencies]
orig = { path = "crates/orig", package = "molde-orig" }
r00  = { path = "crates/r00",  package = "molde-r00" }
r01  = { path = "crates/r01",  package = "molde-r01" }
```

(Cargo refuses the same package name twice in one graph, so each copy is renamed; see OPEN_QUESTIONS Q6.)

For each eligible function `f`:

1. **Input generation**: `proptest` strategies (shrinking comes for free).
   - std types: `any::<T>()` with sane size bounds (configurable `max_collection_len`, `max_string_len`).
   - user types: the generated strategy builds `orig::T`, then converts it to `rK::T` either through a **generated
     structural conversion** (definitions are identical copies, so molde can emit `fn conv(orig::T) -> rK::T` from the AST
     for fully public types) or through a serde JSON round-trip.
   - user-provided strategies in `molde.toml` / a `molde_strategies.rs` file take priority.
2. **Execution**: call `orig::f(x)` and `rK::f(conv(x))` under `catch_unwind`, each with a timeout (run in a child
   process or thread with a deadline. A hang is an observation: `Timeout`).
3. **Comparison**: the `Observation` enum is `Value(normalized) | Panic(Option<msg>) | Timeout`.
   - Values are compared with `==` after conversion back to orig types, or through a normalized serde JSON form.
   - Normalizers (configurable per function): float epsilon/ULPs, unordered collections, `Err` compared by variant only,
     panic messages ignored (default) or compared.
4. **Shrinking**: on divergence, let proptest shrink, and record the **minimal input** plus both observations.
5. **Budget**: `cases_per_fn` (default 2_000), with an optional time cap per function.

Output: `divergences.jsonl` (one line per minimal divergence, including function, rebuild id, input (Debug + JSON),
observations and seed).

#### Self-calibration (mandatory, `molde calibrate`, also run automatically at the start of `molde run`)

- **Identity check**: orig vs a verbatim copy of orig ⇒ must produce **0 divergences**. Any divergence means
  nondeterminism in the target (hash ordering, time, randomness). Those functions get tagged `nondeterministic` and
  excluded or normalized.
- **Sensitivity check**: orig vs a few known-divergent variants (generated with simple AST mutations by
  molde itself: flip a comparison, off-by-one in a range, swap a branch). It must detect ≥ the expected fraction. If it
  can't, the generator is too weak for this function, and the report says so instead of claiming tightness.

### 5.5 molde-classify

For each function, with the original **O** and the successful rebuilds **R1..Rn**:

- **Overfit**: the rebuild passes the visible tests but fails ≥1 hidden test, **or** its source contains literals copied from
  visible test inputs in a suspicious pattern (a heuristic: match arms or `if` chains on test literals). Overfit
  rebuilds are reported separately and **excluded** from the tightness index.
- For each minimal divergent input `x`, evaluate O and **all** the rebuilds on `x`:
  - **Surprise**: ≥ `consensus_k` rebuilds (default ⌈2n/3⌉, min 3) produce the same observation, and O differs.
    ⇒ "Your original does something independent implementations didn't converge on. Either a hidden requirement
    (add a test) or a bug."
  - **Ambiguity**: the rebuilds split into ≥2 groups and none reaches consensus ⇒ "the spec is ambiguous here."
  - **Isolated**: a single rebuild differs from O and from the rest ⇒ a low-severity gap (one creative interpretation).
- **Clustering**: group divergences per function by (observation kinds, input shape features: empty/len/sign/
  unicode/boundary values). One cluster = one **gap**, with a representative minimal input.

### 5.6 molde-propose

For each gap:

1. **Concrete regression test** (always): `assert_eq!(f(<minimal input>), <original observation>)`, or
   `#[should_panic]` when the original panics.
2. **Generalized property** (optional, LLM-assisted): ask an agent to turn the cluster into a `proptest` property
   (e.g. "output is always sorted", "len is preserved", "idempotent").
3. **Kill-check** (mandatory for both): a proposal is accepted only if it **passes on O** and **fails on ≥1 rebuild in the
   gap**. Report which rebuilds each proposal kills.
4. `molde propose --apply` writes accepted tests into `tests/molde_gaps.rs` of the target as a patch (`.molde/.../proposals.patch`),
   and never edits the user's files without `--apply`.
5. **Surprise gaps** are proposed with a comment: `// molde: surprise — confirm this is intended behavior, otherwise it may be a bug`.

### 5.7 molde-report

- `report.json`: the canonical, versioned schema (`schema_version`).
- `report.md`: a human summary (see §6), and the top gaps with minimal inputs and proposed tests.
- Terminal summary with the index per crate and the worst 10 functions.
- Every number is shown with **N, budget and blindness level**. Never a bare score.

---

## 6. Metrics

Per function `f`, with `S` = successful non-overfit rebuilds:

- `rebuild_rate` = successful rebuilds / attempted.
- `overfit_rate` = overfit / successful.
- **`tightness(f)`** = fraction of `S` with **no divergence** found under the budget. Report a 95% Wilson interval.
- `surprises`, `ambiguities`, `isolated` counts.
- Crate-level index = the mean of `tightness(f)` weighted by function size (AST node count of the original body),
  plus the unweighted mean.
- `tightness_after` when the loop runs (I8): re-run with the accepted proposals applied and show the delta.

Report wording rule: *"Under budget B with N rebuilds at blindness level L, X% of independent implementations were
behaviorally indistinguishable from the original."* Never "your tests are X% complete".

---

## 7. Blindness levels

| Level | Agent sees |
|-------|------------|
| `L0` (default) | Signatures, type definitions, visible tests. No comments, no docs. |
| `L1` | L0 + doc comments on public items. |
| `L2` | L1 + README. |

It is recorded in `run.json`. Comparing levels on the same crate is a built-in experiment (`molde run --levels L0,L1`).

---

## 8. Contamination guard

- `molde probe`: for each target function, give the agent **only the signature and the original crate name** (no tests)
  and ask for an implementation. Compute the similarity to the original body (normalized token edit distance over
  the token stream with identifiers erased). Above a threshold ⇒ flag `possibly_memorized`.
- When it is flagged or the crate is popular: enable obfuscation (§5.1.6) and record it in the report.
- Report results from flagged functions separately.

---

## 9. Configuration (`molde.toml`)

```toml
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
```

---

## 10. CLI

```
molde init                      # writes molde.toml with defaults, checks docker/toolchain
molde extract                   # builds blank crate + hidden split
molde probe                     # contamination probe
molde rebuild [-n 5]            # runs agents in sandboxes
molde calibrate                 # identity + sensitivity checks
molde diff                      # differential harness
molde classify
molde propose [--apply]
molde report [--format md|json]
molde run [--loop]              # everything; --loop = apply proposals and re-run once
molde cost                      # estimated vs actual cost of a run
```

Exit codes: `0` ok, `1` the tightness threshold (`--fail-under 0.8`) was not met (CI mode), `2` usage/config error, `3`
calibration failed (results untrusted).

---

## 11. Fixtures (the test bed for molde itself)

`fixtures/` contains small crates with **planted gaps** and **pre-written rebuilds** (for `MockAgent`), so the
whole pipeline is tested deterministically without LLMs:

| Fixture | Function | Planted gap | Pre-written rebuilds include |
|---------|----------|-------------|------------------------------|
| `slug` | `slugify(&str) -> String` | Tests are ASCII only | a rebuild that drops non-ASCII, one that transliterates |
| `stats` | `median(&[f64]) -> Option<f64>` | No even-length tests | lower-middle vs average of the two middles |
| `dur` | `parse_duration(&str) -> Result<u64, E>` | No overflow tests | saturating vs error vs panic |
| `range` | `clamp_range(i64, i64, i64) -> i64` | No `lo > hi` test | swap, panic, return lo |
| `tight` | `add(u8, u8) -> Option<u8>` | **None** (fully specified) | correct variants only ⇒ tightness must be 1.0 |
| `buggy` | `is_leap(u32) -> bool` | Original has a planted **bug** (century rule), tests don't cover it | correct rebuilds ⇒ must be classified **surprise** |
| `overfit` | `fizz(u32) -> String` | — | a rebuild that hardcodes test inputs ⇒ must be **overfit** |

Golden expectations live in `fixtures/<name>/expected.json` (the gaps found, their classification, and the proposals accepted).

---

## 12. Milestones and tasks (work strictly in order; one task = one PR)

### M0 — Foundations
- **T0.1** Workspace scaffold, crates from §4, `clippy -D warnings`, `rustfmt`, CI (fmt, clippy, test on Linux + macOS), license, `CONTRIBUTING.md`.
- **T0.2** `molde-core`: config parsing (§9) with validation and defaults; the `run.json` model; error types (`thiserror`), `anyhow` only in the CLI.
- **T0.3** ADR-001 (why counterexamples, not equivalence), ADR-002 (proptest as generation/shrinking engine), ADR-003 (sandbox model).

### M1 — Extract
- **T1.1** Function selection + the eligibility check (§5.1.1–2) with unit tests on the fixtures.
- **T1.2** Blanking + helper removal + comment stripping by level; `cargo check` on the output.
- **T1.3** Seeded test split (unit tests, integration tests, doctests).
- **T1.4** Obfuscation with a rename map; round-trip test (the obfuscated blank still compiles, and the visible tests still compile).

### M2 — Sandbox and agents
- **T2.1** `molde-sandbox` docker backend: no network, limits, offline vendored deps, timeout. Tests that prove there is no network and no access to the hidden dir.
- **T2.2** `AgentBackend` trait + `MockAgent`; `molde rebuild` end-to-end on the fixtures with the mock.
- **T2.3** `ClaudeCodeAgent` (headless). Verify the CLI flags; restrict tools to file edits + cargo. Record cost/turns.
- **T2.4** `ApiAgent` minimal loop (Anthropic). Hard budget stop.

### M3 — Differential harness
- **T3.1** Harness generation with Cargo renames; std-type strategies; observations with `catch_unwind` + timeout.
- **T3.2** Shrinking + `divergences.jsonl`.
- **T3.3** Structural conversion codegen for fully public user types; serde fallback.
- **T3.4** Normalizers (§5.4.3).
- **T3.5** `molde calibrate`: identity + sensitivity checks; exit code 3 on failure.

### M4 — Classify and report
- **T4.1** Overfit detection (hidden tests + literal heuristic).
- **T4.2** Surprise / ambiguity / isolated + clustering.
- **T4.3** Metrics (§6) with Wilson intervals; `report.json` schema v1; `report.md`.
- **T4.4** All fixtures match `expected.json` (this is the M4 gate).

### M5 — Propose
- **T5.1** Concrete regression tests + kill-check.
- **T5.2** LLM-generalized properties + kill-check.
- **T5.3** `--apply` patch, and `molde run --loop` with the tightness delta.

### M6 — Contamination
- **T6.1** `molde probe` + the similarity metric + report integration.

### M7 — Benchmark and launch
- **T7.1** Benchmark runner over a list of crates (`bench/crates.toml`), with cost capped per crate.
- **T7.2** Run on 20–30 small pure-logic crates (L0, N=5, obfuscation on). Publish `bench/RESULTS.md`, with gaps, surprises
  (each manually triaged before publishing) and cost per crate.
- **T7.3** README with a 60-second demo on a fixture, and the closed-loop curve.

---

## 13. Roadmap after v0.1

- **v0.2 — Stateful histories**: methods with `&mut self`. Generate random **call sequences**, compare observations after each
  step, and shrink sequences. Unlocks data structures, parsers with state, and state machines.
- **v0.3 — Black-box targets**: CLI programs (stdin/args → stdout/stderr/exit code) and HTTP services (request sequences
  → responses + optional DB snapshot diff). Language-agnostic.
- **v0.4 — Java**: JVM services and libraries through a thin JUnit 5 adapter (contract/hidden annotations), using a fast
  JVM build loop (jloop) as the engine.
- **v0.5 — Contracts instead of examples**: propose formal pre/postconditions (e.g. Verus `requires`/`ensures`) for gaps,
  not just tests. This connects the gap finder to formal verification.
- **v0.6 — "Rewrite readiness" report**: before an AI-driven rewrite of a legacy module, measure whether its suite is tight
  enough to protect the rewrite. (A possible commercial angle; validate with real users before building.)

---

## 14. Experimental hypotheses (what v0.1 must answer)

- **H1**: tightness is weakly correlated with line coverage and with classic mutation score. It measures something different.
- **H2**: surprise detection finds real bugs in real crates (target: ≥1 confirmed in the benchmark).
- **H3**: going from L0 to L1 (docs) raises `rebuild_rate` but not tightness. Docs help agents pass tests, not pin behavior.
- **H4**: the closed loop raises tightness substantially in 1–2 iterations, at an acceptable cost per function.
- **H5**: the average cost per function at N=5 stays under a figure that is publishable as "cheap enough for CI nightly".

Each hypothesis gets a section in `bench/RESULTS.md`: confirmed, rejected or inconclusive, with the data.

---

## 15. Engineering rules for the coding agent

- Work **one task at a time** (§12), in order. Do not start the next task without being asked.
- Every task ships with tests. Use `MockAgent` and the fixtures; **CI never calls an LLM or the network**.
- No `unwrap()`/`expect()` outside tests and the CLI's top level. Errors are typed (`thiserror`) in the library crates.
- Never write to the user's target crate except through `propose --apply`.
- Never copy `hidden_tests/` or the original source into a sandbox. Add a test that asserts this.
- Keep prompts in versioned files, not inline strings.
- Significant design choices get an ADR in `docs/adr/`.
- When something in this spec is ambiguous or turns out to be infeasible, stop and write the question down in
  `docs/OPEN_QUESTIONS.md` instead of guessing.

## 16. Open decisions (do not block M0–M4)

- License: Apache-2.0 (adoption) vs AGPL-3.0 (to keep a commercial option open).
- Final name.
- The default model mix for `rebuild.agents`.
- Whether `report.html` is worth it in v0.1 or waits until the benchmark.
