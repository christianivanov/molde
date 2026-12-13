# Open questions

Questions where SPEC.md is ambiguous, risky or possibly infeasible (SPEC §15). Each entry says which section it
touches, why it matters, a proposed resolution, and when it must be decided. Resolved entries move to the bottom with
the decision and a link to the ADR or PR.

## Methodology

### Q1. Signal vs. noise: will every real function score tightness ≈ 0? — §5.4, §6

On real functions, proptest will almost always find *some* divergence: NaN, overflow, odd unicode, `lo > hi`, inputs no
caller ever passes. If nearly every function scores 0, the index carries no information and the report drowns in
irrelevant gaps.

*Proposal:* let users declare preconditions or "don't care" domains per function (a filter in `molde.toml` or
`molde_strategies.rs`), and report divergences outside them separately. Rank gaps by how much of the input distribution
they cover.
*Decide by:* T3.1. Validate with the spike (Q11).

### Q2. Binary tightness with N=5 gives very wide intervals — §6

`tightness(f)` counts rebuilds with *zero* divergences. With N=5, the 95% Wilson interval for 0/5 is about [0, 0.43],
so most results will be statistically indistinguishable from each other.

*Proposal:* also report a continuous **divergence rate**: the fraction of generated inputs on which a rebuild differs
from the original, averaged over rebuilds. Keep `tightness(f)` as the headline, but use the rate to rank functions.
*Decide by:* T4.3.

### Q3. Weak generators produce false tightness — §5.4.1, §5.4 (calibration)

`any::<String>()` given to `parse_duration` yields `Err` on both sides almost every time, so original and rebuild
"agree". The sensitivity check does not catch this well: simple AST mutants are easier to kill than real semantic
differences on structured inputs.

*Proposal:* seed the generators with the literals in the visible tests (a dictionary), and mutate them. Report, per
function, the share of generated inputs that reach an `Ok`/non-trivial path in the original.
*Decide by:* T3.1.

### Q4. Rebuilds are not really independent — §5.3, §5.5

N rebuilds by the same model with the same prompt tend to converge on the same implementation. This understates gaps,
and consensus means "the model's prior", not "the correct behavior". There is a tension in the prompt: surprise
detection wants *natural* implementations, gap discovery wants *diverse* ones.

*Proposal:* state the claim precisely in the README and the reports: molde measures how much the tests constrain what
an LLM would plausibly write. Consider two prompt modes (`natural`, `diverse`: "pick a different plausible
interpretation where the tests allow it") and a model mix. Measure the pairwise diversity of rebuilds and report it.
*Decide by:* T2.3.

### Q5. The hidden split changes what is measured — §5.1.5, §6

Rebuilds only see ~80% of the suite, so the reported tightness is that of the visible subset, not of the user's suite.
A user with a tight suite can get a lower score simply because some pinning tests were hidden.

*Proposal:* say this explicitly in every report ("measured against the visible split"), or run a second, cheaper pass
with the full suite visible, using the hidden-split pass only for overfit detection.
*Decide by:* T4.3.

## Feasibility

### Q6. Cargo may reject several path dependencies with the same package name — §5.4

The harness depends on `orig`, `r00`, `r01`, … all with `package = "<crate>"` and the same version. Cargo is likely to
fail with a lockfile package collision (not yet verified).

*Proposal:* rewrite `package.name` in each copy (`<crate>_orig`, `<crate>_r00`, …) and adjust `[lib] name`. Check
`links` and `build.rs` too.
*Decide by:* T3.1. Verify with a 10-minute experiment first.

### Q7. `catch_unwind` cannot catch every failure — §5.4.2

A stack overflow, an out-of-memory abort or `panic = "abort"` kills the whole process, and a hung thread cannot be
killed. One bad rebuild would take down the run.

*Proposal:* run each (function, rebuild) batch in a child process. A crash is a new observation (`Crash`), a deadline is
`Timeout`, and the supervisor restarts the worker and continues. Extends the `Observation` enum. [ADR-002](adr/002-proptest-engine.md)
sketches how this interacts with shrinking.
*Decide by:* T3.1.

### Q10. Private helpers referenced by unit tests — §5.1.3

Spec: delete private helpers used only by target functions. But unit tests in `#[cfg(test)] mod tests` often call
private helpers directly; deleting them breaks the visible tests.

*Proposal:* a private helper referenced by any visible test is kept as a blanked signature (`todo!()`) instead of being
deleted.
*Decide by:* T1.2.

## Process

### Q11. Validate the signal before building the infrastructure — §12

M1–M2 build Docker sandboxing, two agents, obfuscation and the contamination probe before anyone has seen what real
rebuilds of real crates produce. If the result is mostly noise (Q1), the priorities change.

*Proposal:* a 1–2 day manual spike: 2–3 small real crates, bodies blanked by hand, 5 rebuilds with Claude Code, a
hand-written proptest harness. Record the gaps found and triage them as interesting vs. noise.
*Decide by:* before M2.

### Q12. `molde cost` has no task — §10, §12

`cost` is in the CLI spec but in no task of §12. (`init` had none either; it was done in T0.2.)

*Proposal:* `cost` goes with T2.3, when real costs exist.

### Q13. Prior art to cite — §2

Meta's "Mutation-Guided LLM-based Test Generation" (ACH, 2025) generates LLM mutants and keeps only tests that kill
them, close to I4. It does not cover rebuilds as whole-implementation mutants (I1) or consensus-based surprise
detection (I2), but the README should cite it and state precisely what is new.

### Q14. Exhaustive enumeration for small input domains — §5.4, §6

When a function's whole input domain is no larger than the budget (`add(u8, u8)` has 65,536 inputs), enumerating it
turns "no divergence" into a proof for that function, and its tightness needs no interval
([ADR-001](adr/001-counterexamples-not-equivalence.md)).

*Proposal:* in T3.1, compute the domain size for finite types (`bool`, `u8`, `i8`, small tuples and enums of them) and
enumerate instead of sampling when it fits in `cases_per_fn`. Report such functions as "exhaustively checked".
*Decide by:* T3.1.

## Resolved

### Q8, Q9. Untrusted code in the harness; agents need network — §5.2, §5.3

Resolved by [ADR-003](adr/003-sandbox-model.md). There are two kinds of sandbox: a rebuild sandbox, for agents, and an
offline execution sandbox, which runs the harness and the hidden tests and never contains an agent. `ApiAgent` runs its
loop on the host and executes tools in an offline container, so the credential never enters it. `ClaudeCodeAgent` runs
inside the container, with egress only to the API host through an allowlisting proxy. Details still to verify in T2.3.

### Toolchain mount — §5.2

§5.2 says "read-only mount of the toolchain". That is impossible on macOS, where containers run in a Linux VM.
[ADR-003](adr/003-sandbox-model.md) supersedes it: the toolchain comes from a `rust` image pinned to the host's Rust
version, and the image digest is recorded in `run.json`.

### Choices made in T0.2 where the spec was silent — §9, §4.1

Reasonable defaults, easy to change; listed so they can be reviewed.

- **Agent syntax.** §9 writes `"api:anthropic:<model>"`, §5.3 writes `"api:other-model"`. Chosen: `api:<provider>:<model>`
  with provider `anthropic` or `openai` (any OpenAI-compatible endpoint). Model names may contain `:`.
- **`rebuild.n` is at most 100**, because rebuild ids are two digits (`r00`–`r99`, §4.1).
- **`consensus_k` given as a number** must be between 2 and `rebuild.n`. With `"auto"` and fewer than 3 rebuilds, no
  surprise can ever be declared (the minimum of 3 is not reachable).
- **`hidden_ratio`** is in `[0, 1)`. Zero is allowed: overfit detection then relies on the literal heuristic only.
- **Normalizers.** `float_ulps` and `float_epsilon` are mutually exclusive. The other options from §5.4.3 are named
  `unordered`, `err_variant_only` and `compare_panic_messages` (default `false`, so panic messages are ignored).
- **Function paths and globs** in `molde.toml` must start with `crate::`. `*` matches within one segment, `**` is a
  whole segment. Matching semantics are defined in T1.1.
- **Unknown keys are errors**, so a typo such as `max_turn` is not silently ignored.
- **Run ids** are the UTC start time, `YYYY-MM-DDTHH-MM-SSZ` (§4.1). Two runs started in the same second would
  collide; acceptable until runs can be started concurrently.
- **`molde init`** writes `molde.toml` in the current directory, refuses to overwrite it without `--force`, and only
  *warns* if cargo or a running Docker daemon is missing.

### License — §16

`LICENSE` in the repository is Apache-2.0, and the crates declare `license = "Apache-2.0"`. Changing to AGPL-3.0 later
is still possible while there are no external contributors; decide before accepting the first outside PR.
