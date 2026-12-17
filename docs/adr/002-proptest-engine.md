# ADR-002: proptest as the input generation and shrinking engine

- **Status:** accepted
- **Date:** 2026-12-13
- **Spec:** §5.4

## Context

The differential harness (§5.4) needs, for every eligible function:

1. **Generation** of inputs for std types and user types, with size bounds, and with user-provided overrides.
2. **Shrinking**, so that every divergence is reported with a minimal input. Minimal inputs drive both clustering
   (§5.5) and the proposed regression tests (§5.6).
3. **Determinism**: everything after the rebuilds must be reproducible from the seed in `run.json` (§4.1).
4. **Code generation**: molde writes the harness as Rust source, so strategies must be expressible as generated code.
5. **Stable Rust**, no nightly, no sanitizer toolchain, on Linux and macOS.

Candidates:

| | Generation | Shrinking | Coverage-guided | Stable Rust | Seeded determinism |
|---|---|---|---|---|---|
| [proptest](https://github.com/proptest-rs/proptest) | Composable strategies | Integrated, structure-aware | No | Yes | Yes |
| [quickcheck](https://github.com/BurntSushi/quickcheck) | `Arbitrary` per type | Per type, weaker for nested data | No | Yes | Partial |
| [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer) + `arbitrary` | From raw bytes | Byte-level minimization | Yes | No (nightly, sanitizers) | Corpus-based |
| [bolero](https://github.com/camshaft/bolero) | Unified front end for fuzzers, property tests and Kani | Depends on the engine | With a fuzzing engine | Partly | Depends on the engine |

## Decision

Use **proptest** for generation and shrinking in the generated harness.

- **Strategies as generated code.** molde emits one strategy per argument type: `any::<T>()` with the configured
  `max_collection_len` and `max_string_len` for std types, a generated strategy for fully public user types (§5.4.1),
  and user strategies from `molde_strategies.rs` when present.
- **One property per (function, rebuild) pair.** The property is "the original and rebuild *k* produce the same
  normalized observation". Shrinking per pair keeps the minimal input tied to a specific rebuild. Classification then
  re-evaluates each minimal input on the original and on **all** rebuilds (§5.5), so nothing is lost by shrinking
  pairwise.
- **Deterministic runners.** Each property runs with `TestRunner::new_with_rng` and a ChaCha `TestRng` seeded from the
  run seed, the function path and the rebuild id, with failure persistence turned off. Verified with proptest 1.12: two
  runs with the same seed produce the same minimal counterexample.
- **Behind an internal seam.** The harness generator talks to proptest through one module, so that a
  coverage-guided backend can be added later without touching classification or reporting.

## Consequences

- **No coverage guidance.** proptest samples blindly, so a divergence behind a narrow branch (a specific prefix, a
  magic number) can be missed, which gives false tightness. Mitigations, in order: the sensitivity calibration
  ([ADR-001](001-counterexamples-not-equivalence.md)) detects functions where the generator is too weak; generators get
  seeded with the literals in the visible tests ([OPEN_QUESTIONS Q3](../OPEN_QUESTIONS.md)); users can supply
  strategies. A fuzzing backend (bolero or cargo-fuzz) is the escalation if the benchmark shows these are not enough.
- **Shrinking needs a live process.** proptest shrinks in-process. A rebuild that crashes the process (stack overflow,
  abort) or hangs loses the shrinking state. The harness therefore runs inside a supervised worker process that the
  supervisor restarts. A crash is recorded with the last input attempted, unshrunk. A timeout is recorded without
  killing the worker, while the number of hung threads stays under a limit. The protocol is designed in T3.1
  ([OPEN_QUESTIONS Q7](../OPEN_QUESTIONS.md)).
- **Generated types need `Debug`, and `Clone` for shrinking.** Inputs are recorded as `Debug` text (always) and JSON
  (when serde is available) in `divergences.jsonl`. The eligibility check (§5.1.2) has to require these bounds.
- **Per-pair runs cost more than one joint run.** With N rebuilds the harness runs N properties per function. This is
  accepted: the budget per function (`cases_per_fn`) is per pair, and N is small (default 5).

## Built in T3.1

The harness follows this decision: one property per pair, `TestRunner::new_with_rng` with a ChaCha `TestRng` seeded
per pair, failure persistence off, proptest pinned at 1.12.0. Shrinking is off until T3.2. The supervised worker is a
process per pair, watched by molde (OPEN_QUESTIONS Q7, resolved). Generated types need `Clone` and `Debug`; the
standard types the harness supports so far have both, and crate types come in T3.3.

## Built in T3.2

Shrinking is on, at most 1,024 steps per divergence, and a pair keeps searching after a divergence, with a generator
derived from its seed, until its cases are spent, 8 distinct divergences are found, or 32 searches have run. A
divergence where a call timed out is not shrunk and ends the pair; a crash keeps the divergences found before it, and
a rebuild's crash is recorded unshrunk. Inputs are written as `Debug` and as JSON by a trait in the harness rather
than serde, so the target does not need serde. Details: OPEN_QUESTIONS, "Choices made in T3.2".

## Built in T3.3 (part 1)

Crate types need neither `Clone` nor `Debug`: the harness generates *mirrors* of them (local types of the same shape,
with `Clone`), and each side builds its own value from a mirror by a generated structural conversion. Fully public
types only; the serde fallback is part 2. Details: OPEN_QUESTIONS, "Choices made in T3.3 part 1".

## Built in T3.3 (part 2)

Types that cannot be built field by field but derive serde's traits still go through mirrors: each side deserializes
the mirror's JSON, and a `prop_filter` keeps the values the original accepts, so shrinking stays within valid
inputs. Details: OPEN_QUESTIONS, "Choices made in T3.3 part 2".

## Built in T3.4

The property is still "the two sides agree", but agreement is per function: observations are trees, compared as text
by default and structurally under `[diff.normalize]`, so shrinking looks for minimal inputs on which the normalized
observations differ. Details: OPEN_QUESTIONS, "Choices made in T3.4".

## Built in T3.5

The harness calibrates itself (SPEC §5.4). The original runs against a verbatim copy of itself, then against mutants of
itself. All the mutants live in one copy of the crate behind a run-time switch, and those that do not compile are
dropped from the compiler's errors. String and integer strategies also draw from the original's own literals (a
dictionary), which the calibration showed to be needed (OPEN_QUESTIONS Q3). Details: OPEN_QUESTIONS, "Choices made in
T3.5".

## Alternatives considered

- **quickcheck.** Simpler, but shrinking is per type rather than integrated, which gives worse minimal inputs for
  nested structures, and it has less control over sizes. Rejected.
- **cargo-fuzz as the main engine.** Much better at reaching deep branches, but it needs nightly and sanitizers, its
  inputs are raw bytes (less readable and harder to turn into tests), and a run has no natural "budget of N cases".
  Kept as a possible backend.
- **bolero.** Attractive as a single front end over property testing, fuzzing and Kani. Not chosen as the first engine
  because it adds an abstraction layer before molde knows which engines it needs. Revisit if a fuzzing backend is
  added.
- **One joint property per function** ("all rebuilds agree with the original"). Fewer runs, but shrinking may drift
  from one rebuild's divergence to another's, and the minimal input would not be attributable. Rejected.
