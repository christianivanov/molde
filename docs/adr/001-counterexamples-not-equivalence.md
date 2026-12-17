# ADR-001: Search for counterexamples, do not prove equivalence

- **Status:** accepted
- **Date:** 2026-12-13
- **Spec:** §1, §5.4, §6

## Context

molde compares an original implementation with independent rebuilds and must say how far they agree. There are two
kinds of answer it could aim for:

- **Equivalence:** "the rebuild and the original behave identically on every input".
- **Counterexamples:** "here is an input on which they differ", or "none was found under this budget".

Deciding whether two programs are equivalent is undecidable in general (Rice's theorem). Practical tools decide it in
restricted settings: bounded model checkers such as [Kani](https://github.com/model-checking/kani) explore every input
up to a bound, and SMT-based equivalence checkers handle loop-free or bounded code. These tools need per-function
harnesses and bounds, struggle with heap-heavy code (strings, maps, vectors of arbitrary length), and can be slow or
inconclusive. molde targets arbitrary pure-logic crates, rebuilt by agents in unpredictable ways, at the cost of a CI
job.

The two answers also fail differently. A counterexample is *definitive*: one concrete input, re-runnable, that anybody
can check. A failure to find one is only *evidence*, whose strength depends on the generator and the budget.

## Decision

molde searches for **counterexamples** by differential testing. It never claims equivalence.

1. A **divergence** is a fact. It is reported with its minimal input and both observations, and can be replayed. Two
   things can make it spurious, and both are handled before it is reported: nondeterminism in the target (the identity
   calibration in §5.4) and differences the user does not care about (normalizers, §5.4.3).
2. **No divergence** is a measurement under conditions. Every "no divergence" result, and every number derived from
   it, is reported with the budget, the number of rebuilds and the blindness level (§6). molde never writes "equivalent",
   "complete" or "proven".
3. Because absence of evidence is only as good as the search, the harness must **prove its own power** before its
   silence counts: the sensitivity calibration (§5.4) checks that deliberately broken variants are caught. A function
   whose generator fails calibration gets no tightness value, and the report says why.

## Consequences

- **Tightness is an upper bound.** A larger budget or a better generator can only find more divergences, so the
  measured tightness can only go down. Reports say so.
- **Every gap is actionable.** Each comes with a concrete input, which is exactly what a regression test needs (§5.6).
  An equivalence checker that answered "not equivalent" without a witness would be less useful here.
- **Generator quality becomes the main risk** (false tightness). This is accepted, and tracked in
  [OPEN_QUESTIONS Q3](../OPEN_QUESTIONS.md). The generation engine is chosen in [ADR-002](002-proptest-engine.md).
  `molde calibrate` (T3.5) measures the risk per function: the generator must tell the original from mutants of it,
  or the function gets no tightness value.
- **Proof stays possible where it is cheap.** When a function's whole input domain is smaller than the budget (for
  example `add(u8, u8)`, 65,536 inputs), exhaustive enumeration turns "no divergence" into a proof for that domain.
  This fits the decision, because it is still a search for counterexamples, only a complete one. Tracked as
  [OPEN_QUESTIONS Q14](../OPEN_QUESTIONS.md).
- **Formal methods remain a later layer, not the core.** Roadmap v0.5 (proposing contracts) can hand specific gaps to
  tools like Kani or Verus without changing how molde measures.

## Alternatives considered

- **Bounded model checking (Kani) as the main engine.** Sound up to its bounds and good at finding corner cases, but it
  needs bounds for every collection and string, does not scale to arbitrary crates, and tells nothing outside its
  bounds either. Rejected as the core; kept as a possible complement.
- **Symbolic execution or SMT-based equivalence checking.** Same scaling limits, plus no mature Rust tooling for
  whole-crate use.
- **Reporting only "divergent / not divergent" without calibration.** Cheaper, but a weak generator would make every
  suite look tight. Rejected: an unqualified silence is the most misleading output molde could produce.
