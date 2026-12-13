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

Fixtures are added together with the tasks that need them, starting with T1.1.
