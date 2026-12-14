# Fixtures

Small crates with **planted gaps** and **pre-written rebuilds**. `MockAgent` serves the rebuilds, so the whole pipeline
is tested deterministically, without LLMs or network. See [SPEC.md §11](../SPEC.md#11-fixtures-the-test-bed-for-molde-itself).

Each fixture will look like this:

```
fixtures/<name>/
├── Cargo.toml, src/, tests/   # the target crate
├── rebuilds/<id>/             # pre-written rebuilds for MockAgent
└── expected.json              # golden gaps, classifications and accepted proposals
```

The seven crates of §11 exist since T1.1, with their original code and tests. Each fixture's own tests pass (CI
checks this). The plain `//` comment at the top of each `src/lib.rs` says what is planted. It is not a doc comment,
so agents never see it, at any blindness level. Pre-written rebuilds and `expected.json` arrive with the tasks that need them
(T2.2 and M4).
