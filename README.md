# molde

**How much of your code's behavior do your tests actually determine?**

[![CI](https://github.com/christianivanov/molde/actions/workflows/ci.yml/badge.svg)](https://github.com/christianivanov/molde/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

<p align="center">
  <img src="assets/pipeline.svg" width="100%" alt="One molde run on the median() fixture. 01 target: the original crate. 02 extract: function bodies become todo!(), 80% of the tests stay visible and 20% are hidden. 03 rebuild: five agents rebuild the crate in a sandbox that never sees the original; four pass the visible tests. 04 diff, offline: on the shrunk input [0.0, 1.0] the original and two rebuilds return Some(0.5), two rebuilds return Some(0.0). 05 classify: the rebuilds split two against two, an ambiguity. 06 propose: a test asserting Some(0.5) passes on the original and kills the two divergent rebuilds, so it is accepted. 07 report: spec tightness with a 95% Wilson interval. The accepted test feeds back into the next run. The original and the hidden tests only ever reach the offline sandbox.">
</p>

> **Status: pre-alpha, research prototype.** The design is complete ([SPEC.md](SPEC.md)). The implementation is under
> way: `molde extract`, `rebuild`, `calibrate`, `diff`, `classify`, `propose` and `report` work on the project's test
> fixtures; `propose --apply` and the closed loop do not exist yet. No results have been measured: the examples below
> come from those fixtures, which have planted gaps, and they show what molde is designed to report.

*Molde* is Spanish for *mold*. The tests are the mold, and the code is what gets cast from it.

---

## Abstract

Code is becoming cheap to produce and expensive to verify. If a test suite is to serve as the specification from which
code can be regenerated, we need to know how much of the behavior it actually fixes. Line coverage measures what the
tests execute. Mutation testing measures whether they notice small edits. Neither measures whether the tests
**determine** the behavior.

molde estimates this directly. It deletes the implementation of a library, asks *N* independent AI agents to rebuild it
from the tests alone, and searches each rebuild for inputs where it behaves differently from the original. Every
divergence is a behavior the suite leaves open. Each rebuild works as a **semantic mutant**: not a one-token change,
but a complete, independently written alternative that passes the suite.

The rebuilds also carry information as a group. Where they **agree with each other and disagree with the original**,
the original is an outlier, which points to either an unstated requirement or a bug, found without writing an oracle.
Where they **disagree among themselves**, the specification is ambiguous. For every gap, molde proposes a test and keeps
it only if it passes on the original and fails on at least one rebuild, so every accepted test removes a behavior that
someone actually wrote.

The result is a *spec tightness* index per function, module and crate. It is always stated with the conditions it
depends on: the number of rebuilds, the input budget, and how much context the agents saw.

---

## Contents

1. [Motivation](#1-motivation)
2. [Conceptual model](#2-conceptual-model)
3. [Method](#3-method)
4. [Metrics](#4-metrics)
5. [Worked examples](#5-worked-examples)
6. [Validity: what could make the numbers wrong](#6-validity-what-could-make-the-numbers-wrong)
7. [Related work](#7-related-work)
8. [Research questions](#8-research-questions)
9. [Scope](#9-scope)
10. [Usage (planned)](#10-usage-planned)
11. [Status and roadmap](#11-status-and-roadmap)

---

## 1. Motivation

Two shifts make the question urgent.

- **Code is increasingly written, rewritten and migrated by AI agents.** An agent asked to rewrite a module will treat
  the test suite as the definition of "correct". Whatever the suite does not pin down, the rewrite is free to change.
- **Tests are becoming the durable artifact.** If implementations can be regenerated, the specification is what must be
  maintained, reviewed and trusted. A specification that is silent on important cases is a liability.

The existing adequacy measures answer neighbouring questions:

| Measure | Question it answers | What it misses |
|---------|---------------------|----------------|
| Line / branch coverage | Did the tests *execute* this code? | Executed code can be unchecked. Assertions may be weak or absent. |
| Mutation score | Do the tests *notice* small syntactic edits? | Whole design decisions (rounding mode, empty-input behavior, error vs. panic) can be left open by a suite that kills every mutant. |
| **Spec tightness (molde)** | Would an *independent reimplementation* from these tests behave the same? | See [§6](#6-validity-what-could-make-the-numbers-wrong). |

---

## 2. Conceptual model

### 2.1 A test suite defines a set of programs, not a program

Let $\mathcal{I}$ be the input domain of a function and $\mathcal{O}$ its observable outcomes: a returned value, a
panic, or a timeout. A test suite $T$ accepts or rejects candidate implementations, so it defines a set:

$$
\mathrm{Impl}(T) = \lbrace\ p : \mathcal{I} \to \mathcal{O} \ \mid\ p \text{ passes } T\ \rbrace
$$

The original implementation $p_0$ is one member. When the domain is infinite and the suite is finite,
$\mathrm{Impl}(T)$ is infinite: $p_0$ can always be changed on an input that no test touches. "Is my suite complete?"
therefore always has the answer *no*. Deciding whether two programs are equivalent is undecidable in general anyway.

### 2.2 Only plausible implementations matter

Most members of $\mathrm{Impl}(T)$ are absurd: a program that matches $p_0$ everywhere except that it returns 42 on
input 7,341. Nobody writes that, so a suite should not be blamed for allowing it. What matters in practice is the set of
implementations that a competent developer, or today an AI agent, would **plausibly** write given the tests.

molde makes this precise. A rebuild agent $A$, given context level $L$, induces a probability distribution
$D_{A,L}(\cdot \mid T)$ over $\mathrm{Impl}(T)$. Each successful rebuild is one sample from it. The quantity molde
estimates is

$$
\tau(T) = \Pr_{p\, \sim\, D_{A,L}(\cdot \mid T)} \left[\ p \equiv_{\mu, B} p_0\ \right]
$$

where $p \equiv_{\mu,B} p_0$ means that no divergence was found among $B$ inputs drawn from the generator $\mu$.

In words: **the probability that a plausible, independent reimplementation written from your tests is behaviorally
indistinguishable from your code.**

This is deliberately not a property of $T$ alone. It depends on the agent, on what the agent sees, on the input
generator and on the budget. molde never reports the number without them.

### 2.3 Rebuilds are semantic mutants

Mutation testing asks the dual question: of the programs *near* $p_0$, how many does $T$ reject? Rebuilds probe the
*far* neighbourhood instead: programs written from scratch that $T$ accepts.

| | Classic mutant | Rebuild |
|---|---|---|
| Origin | One syntactic edit of $p_0$ | Written independently, without seeing $p_0$ |
| Relation to $T$ | Usually fails $T$, and the question is whether it does | Passes $T$ by construction |
| What it reveals | Tests that would not detect an edit | Behaviors that the tests do not determine |
| Typical finding | "No test checks this `<` vs `<=`" | "Your tests never say what happens with an even-length input" |

### 2.4 Agreement between rebuilds is evidence

At an input $x$ where some rebuild diverges, look at the distribution of outcomes across all rebuilds. Its shape tells
two different stories.

- **Concentrated on a value $v \ne p_0(x)$: surprise.** Independent implementations converged, and the original is the
  outlier. Either the original encodes a requirement that is not written down in the tests, or it has a bug. This is a
  test oracle obtained for free. The underlying intuition is that of N-version programming, used here to diagnose
  rather than to mask faults.
- **Spread across several values: ambiguity.** The tests, together with the implementers' common sense, do not settle
  the case. A human has to decide what should happen.

Consensus is evidence, not truth. Rebuilds produced by similar models share their biases. Knight and Leveson showed in
1986 that independently written programs fail on correlated inputs. molde therefore treats a surprise as a lead to
triage, never as an automatic bug report.

### 2.5 Closing gaps monotonically

For a gap, molde proposes a test $t$ and accepts it only if it passes the **kill-check**:

$$
p_0 \text{ passes } t \quad \text{and} \quad \exists\, r \in R_{\text{gap}} :\ r \text{ fails } t
$$

An accepted test is consistent with the current behavior and strictly shrinks $\mathrm{Impl}(T)$. More usefully, it
removes an alternative that was observed, rather than a hypothetical one. Re-running molde after applying the proposals
yields a curve of tightness against iterations: the closed loop.

---

## 3. Method

The diagram at the top of this page shows one run end to end, on the `median()` fixture.

1. **Extract.** Parse the crate and replace the bodies of the selected public functions with `todo!()`. Private helpers
   used only by them are deleted, so the agent has to reinvent the internal structure. Signatures, types and the visible
   tests are kept. A seeded 20% of the tests is held back as **hidden tests** and never shown to an agent. Comments are
   stripped according to the **blindness level**. Optionally, identifiers are obfuscated.
2. **Rebuild.** *N* agents work independently, each in a fresh sandbox with no access to the original source, the hidden
   tests, the git history or the network. Each one runs until the visible tests pass or its budget runs out (turns, wall
   time and a dollar cap).
3. **Calibrate.** Before trusting anything, the harness checks itself. The original compared with a verbatim copy must
   produce zero divergences, which detects nondeterminism. Deliberately broken variants (a flipped comparison, an
   off-by-one) must be detected, which checks that the input generator is strong enough. If calibration fails, molde
   says so and reports no tightness for that function.
4. **Diff.** A generated harness links the original and every successful rebuild into one binary. It feeds all of them
   the same property-based inputs ([proptest](https://github.com/proptest-rs/proptest)) and compares the outcomes:
   values, panics and timeouts. Every divergence is shrunk to a minimal input.
5. **Classify.** Rebuilds that pass the visible tests but fail hidden ones, or that hardcode test literals, are flagged
   as **overfit** and excluded. Every remaining divergent input is evaluated on the original and on all the rebuilds, and
   classified as **surprise**, **ambiguity** or **isolated**. Divergences with the same shape are clustered into one
   **gap**.
6. **Propose.** Each gap gets a concrete regression test (and optionally a generalized property). Only tests that pass
   the kill-check are kept. With `--apply`, they are written to `tests/molde_gaps.rs` as a reviewable patch.
7. **Report.** JSON (canonical, versioned schema), Markdown, and a terminal summary.

Every step after the rebuilds is deterministic for a fixed seed. Rebuilds are cached as artifacts, so a run can be
reproduced from its `run.json`.

### Blindness levels

What the agent sees is a controlled variable, recorded with every result.

| Level | Agent sees |
|-------|------------|
| `L0` (default) | Signatures, type definitions, visible tests. No comments, no docs. |
| `L1` | L0 plus the doc comments on public items. |
| `L2` | L1 plus the README. |

Comparing levels on the same crate is a built-in experiment. It answers whether documentation pins behavior, or only
helps agents pass tests.

---

## 4. Metrics

For a function $f$, let $S$ be its successful, non-overfit rebuilds, and let $k$ be the number of them in which no
divergence was found.

| Metric | Definition |
|--------|------------|
| `rebuild_rate` | Successful rebuilds / attempted rebuilds |
| `overfit_rate` | Overfit rebuilds / successful rebuilds |
| `tightness(f)` | $\hat\tau = k / \lvert S \rvert$, with a 95% Wilson score interval |
| Divergence rate | Share of generated inputs on which a rebuild differs from the original, averaged over $S$; ranks functions |
| `surprises`, `ambiguities`, `isolated` | Number of gaps of each class |
| Crate index | Mean of $\hat\tau$ over functions, weighted by function size (AST nodes), plus the unweighted mean |
| `tightness_after` | $\hat\tau$ after applying the accepted proposals, and the delta |

The Wilson interval is used because samples are small. With $n = \lvert S \rvert$ and $z = 1.96$:

$$
\frac{\hat\tau + \frac{z^2}{2n} \pm z \sqrt{\frac{\hat\tau(1-\hat\tau)}{n} + \frac{z^2}{4n^2}}}{1 + \frac{z^2}{n}}
$$

With five rebuilds the interval is wide. A function where all five rebuilds diverge has $\hat\tau = 0$, with an interval
of roughly $[0,\ 0.43]$. molde reports the interval instead of hiding it.

**Reporting rule.** molde never says "your tests are 80% complete". It says:

> *Under a budget of 2,000 cases per function, with 5 rebuilds at blindness level L0, 80% of independent
> implementations were behaviorally indistinguishable from the original.*

---

## 5. Worked examples

These examples come from the test fixtures in [SPEC.md §11](SPEC.md#11-fixtures-the-test-bed-for-molde-itself). Each
fixture is a crate with a **planted** gap and hand-written rebuilds, and molde's own test suite checks that it finds
them. They illustrate the intended output. They are not measurements.

### 5.1 Ambiguity: `median`

```rust
pub fn median(xs: &[f64]) -> Option<f64>
```

Every test uses an odd-length input. Two reasonable rebuilds pass them all:

| Input | Original | Rebuild A (lower middle) | Rebuild B (mean of middles) |
|-------|----------|--------------------------|-----------------------------|
| `[1.0, 3.0, 2.0]` | `Some(2.0)` | `Some(2.0)` | `Some(2.0)` |
| `[0.0, 1.0]` | `Some(0.5)` | `Some(0.0)` | `Some(0.5)` |

The rebuilds disagree with each other on even-length inputs, so this is an **ambiguity**. The proposed test pins the
original's choice, and it kills rebuild A:

```rust
#[test]
fn median_g00() {
    assert_eq!(stats::median(&[0.0, 1.0]), Some(0.5));
}
```

The input is shortened here: the one molde finds today is longer, because shrinking removes one element at a time and
an odd length hides the difference ([Q18](docs/OPEN_QUESTIONS.md)).

### 5.2 Surprise: `is_leap`

```rust
pub fn is_leap(year: u32) -> bool
```

The original has a planted bug: it forgets that multiples of 400 are leap years. The tests cover the 4- and 100-year
rules (2024, 2023, 1900) but no multiple of 400, so they pass. Every rebuild implements the full Gregorian rule.

| Input | Original | Rebuilds (5 of 5) |
|-------|----------|-------------------|
| `0` | `false` | `true` |

Year 0 is the smallest multiple of 400; 2000 gives the same. All the rebuilds agree and the original is the outlier, so
this is a **surprise**. The proposal is emitted with a warning, because the right fix might be the code and not the
test:

```rust
// molde: surprise — confirm this is intended behavior, otherwise it may be a bug.
// In 5 of 5 independent implementations that pass the other tests, it returns true.
#[test]
fn is_leap_g00() {
    assert!(!buggy::is_leap(0));
}
```

### 5.3 Overfit: `fizz`

One rebuild of `fizz(u32) -> String` passes every visible test by matching on the exact inputs those tests use. Its
match arms compare the input with six literals of the visible tests, so it is flagged **overfit** and excluded from the
index; a rebuild that special-cased only the visible inputs would also fail the hidden tests. It does not count as
evidence of a gap.

### 5.4 Fully specified: `add`

```rust
pub fn add(a: u8, b: u8) -> Option<u8>
```

The tests cover overflow, so all rebuilds agree with the original on every input. Expected tightness: 1.0. This fixture
guards against false positives.

---

## 6. Validity: what could make the numbers wrong

molde's numbers are only as good as its assumptions. These are the known threats, and how the design addresses each.
The open ones are tracked in [docs/OPEN_QUESTIONS.md](docs/OPEN_QUESTIONS.md).

| Threat | Effect | Mitigation |
|--------|--------|------------|
| **Correlated rebuilds.** Agents built on similar models share priors. | Gaps that no agent would think of go unseen, so tightness is overestimated. Consensus may reflect a shared bias. | A mix of models per run; a diversity-seeking prompt mode; pairwise diversity of rebuilds reported. Surprises are triaged by a human. |
| **Weak input generator.** Random inputs miss the interesting region (a parser fed random strings returns `Err` everywhere). | False tightness. | Sensitivity calibration; generators seeded with the literals in the tests; user-provided strategies. |
| **Irrelevant divergences.** NaN, overflow or inputs no caller ever passes. | Tightness near zero everywhere; noisy reports. | Normalizers (float tolerance, unordered collections, error variants); declared preconditions (planned). |
| **Memorization.** The model may recall a popular crate instead of rebuilding it from the tests. | Rebuilds copy the original, so tightness is overestimated. | Identifier obfuscation; a memorization probe that flags functions an agent can reproduce from the signature alone. |
| **Overfitting.** Agents may special-case test inputs. | Spurious divergences. | Hidden tests and a literal-matching heuristic; overfit rebuilds are excluded. |
| **Hidden split.** Agents see only ~80% of the suite. | Rebuilds that fail a hidden test leave $S$, even honest ones: the overfit rate is overestimated, and intervals are wider. | The split and the evidence of each overfit are in every report. |
| **Nondeterminism in the target.** Hash ordering, time, randomness. | Spurious divergences. | Identity calibration detects it; the affected functions are excluded or normalized. |
| **Finite budget.** Absence of a divergence is not proof of equivalence. | Tightness is an upper bound under the budget. | The budget is part of every reported number. |

---

## 7. Related work

molde combines ideas with a long history. Its contribution is the combination: sampling independent implementations
that are consistent with a suite in order to measure how much the suite determines, and using agreement between them as
an oracle.

- **Test adequacy and the oracle problem.** Goodenough and Gerhart, *Toward a Theory of Test Data Selection* (1975);
  Weyuker, *On Testing Non-Testable Programs* (1982); Barr et al., *The Oracle Problem in Software Testing: A Survey*
  (2015).
- **Mutation testing.** DeMillo, Lipton and Sayward, *Hints on Test Data Selection* (1978). In Rust,
  [cargo-mutants](https://github.com/sourcefrog/cargo-mutants). molde's rebuilds are whole-program, semantically
  motivated mutants that pass the suite by construction.
- **LLM-generated mutants.** Foster et al., *Mutation-Guided LLM-based Test Generation at Meta* (2025), generate
  mutants with an LLM and keep only tests that kill them, which is close to molde's kill-check. molde differs in what
  it mutates (independent rebuilds from the tests, not edits of the code) and in using agreement between rebuilds as an
  oracle.
- **N-version programming.** Avizienis, *The N-Version Approach to Fault-Tolerant Software* (1985); Knight and Leveson,
  *An Experimental Evaluation of the Assumption of Independence in Multiversion Programming* (1986). molde uses
  multiple versions to diagnose a specification, and inherits the independence problem.
- **Differential testing.** McKeeman, *Differential Testing for Software* (1998).
- **Property-based testing.** Claessen and Hughes, *QuickCheck* (2000); [proptest](https://github.com/proptest-rs/proptest)
  for Rust, which molde uses for generation and shrinking.
- **Behavioral agreement among generated programs.** AlphaCode (Li et al., 2022) clusters sampled programs by their
  behavior on generated inputs, and CodeT (Chen et al., 2022) ranks them by agreement with generated tests. Both use
  agreement to *select* a program. molde uses disagreement to *evaluate the tests*.
- **Overfitting to tests.** Smith et al., *Is the Cure Worse Than the Disease? Overfitting in Automated Program Repair*
  (2015), which also uses held-out tests to detect it.
- **Specification mining.** Ammons, Bodík and Larus, *Mining Specifications* (2002); Ernst et al., Daikon (2001). They
  infer specifications from code. molde measures how much of the code a specification determines.

---

## 8. Research questions

v0.1 is built to answer five hypotheses on a benchmark of 20 to 30 small, pure-logic crates (L0, N = 5, obfuscation
on). Each will be reported as confirmed, rejected or inconclusive, with the data, in `bench/RESULTS.md`.

| | Hypothesis |
|---|---|
| **H1** | Tightness is only weakly correlated with line coverage and with mutation score: it measures something different. |
| **H2** | Surprise detection finds real bugs in real crates (target: at least one confirmed). |
| **H3** | Documentation (L0 → L1) raises the rebuild rate but not tightness: docs help agents pass tests, not pin behavior. |
| **H4** | The closed loop raises tightness substantially within one or two iterations, at an acceptable cost per function. |
| **H5** | The cost per function at N = 5 is low enough to run nightly in CI. |

A negative result for any of them is still a result, and will be published as one.

---

## 9. Scope

**v0.1 targets Rust library crates.** It analyzes `pub` functions that do not take `self` and whose arguments and return
types are built from primitives, `String`/`&str`, `Vec`, `Option`, `Result`, tuples, arrays, std maps and sets, and user
types that are fully public or implement serde. Other functions are blanked but reported as skipped.

**Out of scope for v0.1:**

- Proving equivalence (impossible in general; molde searches for counterexamples).
- Methods with `&mut self` and call sequences (v0.2).
- `async`, `unsafe`/FFI-heavy, macro-heavy and proc-macro crates.
- Performance, memory, concurrency interleavings and other non-functional properties.

---

## 10. Usage (planned)

None of these commands works yet. This is the interface the specification defines.

```sh
molde init             # write molde.toml with defaults, check docker and the toolchain
molde run              # extract → rebuild → calibrate → diff → classify → propose → report
molde run --loop       # apply the accepted proposals and re-run once, showing the delta
molde propose --apply  # write accepted tests to tests/molde_gaps.rs as a patch
molde run --fail-under 0.8   # CI mode: exit 1 if tightness is below the threshold
```

The individual steps (`extract`, `rebuild`, `calibrate`, `diff`, `classify`, `propose`, `report`, `probe`, `cost`) can
also be run one at a time. molde never modifies your crate unless you pass `--apply`. Run artifacts go in
`.molde/runs/<run-id>/`.

**Cost.** molde is free. The rebuilds use AI agents, through Claude Code or an LLM API key, so real runs cost money.
Every rebuild has a hard budget (turns, wall time, and a dollar cap that defaults to $2), and `molde cost` reports the
actual spend. Measuring that cost is hypothesis H5.

---

## 11. Status and roadmap

| Milestone | Content | Status |
|-----------|---------|--------|
| M0 | Workspace, configuration, [ADRs](docs/adr/) | done |
| M1 | Extraction: blank crate, test split, obfuscation | done |
| M2 | Sandbox and agents (mock, Claude Code, API) | in progress |
| M3 | Differential harness and calibration | done |
| M4 | Classification, metrics, reports | done |
| M5 | Proposals, kill-check, closed loop | in progress |
| M6 | Contamination probe | |
| M7 | Benchmark on real crates and published results | |

After v0.1: stateful call sequences (v0.2), black-box CLIs and HTTP services (v0.3), Java (v0.4), proposing formal
contracts instead of examples (v0.5), and a "rewrite readiness" report for legacy code about to be rewritten (v0.6).
Details in [SPEC.md §13](SPEC.md#13-roadmap-after-v01).

### Building from source

Requires stable Rust.

```sh
cargo build --workspace
cargo test --workspace
cargo run -p molde-cli -- --help
```

Developing molde needs no AI access: its test suite uses a mock agent that replays pre-written rebuilds, and CI never
calls an LLM or the network.

### Project documents

- [SPEC.md](SPEC.md): the full design, task list and hypotheses.
- [docs/OPEN_QUESTIONS.md](docs/OPEN_QUESTIONS.md): known risks and unresolved design questions.
- [docs/adr/](docs/adr/): architecture decision records.
- [CONTRIBUTING.md](CONTRIBUTING.md): how work is organized and the rules every change follows.

## License

[Apache License 2.0](LICENSE).
