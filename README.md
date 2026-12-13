# molde

**How much of your code's behavior do your tests actually pin down?**

molde deletes the implementation of a Rust crate, asks several independent AI agents to rebuild it from the tests
alone, and then searches for inputs where a rebuild behaves differently from the original. Every difference it finds
is a behavior your tests do not determine.

> **Status: pre-alpha.** The design is in [SPEC.md](SPEC.md). Implementation has just started, and no command works yet.
> Everything below describes what v0.1 is meant to do.

*Molde* is Spanish for *mold*: the tests are the mold, and the code is what gets cast from it.

## Why

Writing code is getting cheap. Checking it is not. If tests are the real specification and code can be regenerated,
the question that matters is no longer "what percentage of lines do my tests execute?" but "if someone (or something)
rewrote this from my tests, would it still behave the same?"

Line coverage does not answer that, and neither does classic mutation testing, which only checks that small syntactic
edits get caught. An AI rebuild is a whole alternative implementation that passes your suite. Where it differs from
the original, your suite left the behavior open.

## How it works

```
extract ──► rebuild ×N ──► diff ──► classify ──► propose ──► report
```

1. **Extract.** Blank the bodies of the public functions (`todo!()`), keep signatures, types and most of the tests.
   A seeded share of the tests is held back to detect rebuilds that overfit.
2. **Rebuild.** N agents, each in an isolated sandbox with no network and no access to the original, fill in the
   blanks until the visible tests pass.
3. **Diff.** A generated harness runs the original and every rebuild on the same property-based inputs (proptest) and
   shrinks every divergence to a minimal input.
4. **Classify.** Each divergence is evaluated on the original and on all the rebuilds:
   - **Surprise**: the rebuilds agree with each other and the original differs. Either the original has a hidden
     requirement, or it has a bug.
   - **Ambiguity**: the rebuilds disagree among themselves. Your tests leave this case open.
   - **Isolated**: one rebuild made an unusual choice.
5. **Propose.** For each gap, molde writes a test and keeps it only if it passes on the original **and** fails on at
   least one rebuild. No test is proposed unless it closes a gap.
6. **Report.** A *tightness index* per function and crate, always stated with its conditions, for example: *"Under a
   budget of 2,000 cases with 5 rebuilds at blindness level L0, 60% of independent implementations were behaviorally
   indistinguishable from the original."*

molde does not prove equivalence. No finite suite determines a program. molde searches for counterexamples, and it
checks its own harness first: the original compared with itself must show zero differences, and deliberately broken
variants must be caught.

## What it is for

- Finding the behaviors your tests leave open, each with a minimal example and a ready-to-use test.
- Finding bugs without writing an oracle, when independent rebuilds agree and your code does not.
- Checking whether a suite is strong enough to protect an AI-driven rewrite.

## Scope of v0.1

Supported: Rust library crates; `pub` functions that do not take `self`, whose arguments and return types are built
from std types or fully public / serde types.

Not yet: methods with `&mut self` and call sequences (v0.2), CLIs and HTTP services (v0.3), `async`, `unsafe`/FFI,
proc-macro crates, and non-functional properties such as performance. See the [roadmap](SPEC.md#13-roadmap-after-v01).

## Cost

molde itself is free. Rebuilds use AI agents, and real runs therefore cost money: either through Claude Code or through
an LLM API key. Every rebuild has a hard budget (turns, wall time and a dollar cap, `max_cost_usd`, default $2), and
`molde cost` will report actual spend per run. Developing and testing molde costs nothing: the test suite uses a mock
agent that replays pre-written rebuilds, and CI never calls an LLM.

## Building from source

Requires stable Rust.

```sh
cargo build --workspace
cargo test --workspace
cargo run -p molde-cli -- --help
```

Docker will be needed for sandboxed rebuilds once they are implemented.

## Project documents

- [SPEC.md](SPEC.md): the full design, task list and experimental hypotheses.
- [docs/OPEN_QUESTIONS.md](docs/OPEN_QUESTIONS.md): known risks and unresolved design questions.
- [docs/adr/](docs/adr/): architecture decision records.
- [CONTRIBUTING.md](CONTRIBUTING.md): how work is organized and the rules every change follows.

## License

[Apache License 2.0](LICENSE).
