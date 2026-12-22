# Fixtures

Small crates with **planted gaps** and **pre-written rebuilds**. `MockAgent` serves the rebuilds, so the whole pipeline
is tested deterministically, without LLMs or network. See [SPEC.md §11](../SPEC.md#11-fixtures-the-test-bed-for-molde-itself).

Each fixture looks like this:

```
fixtures/<name>/
├── Cargo.toml, src/, tests/   # the target crate
├── rebuilds/<id>/             # pre-written rebuilds for MockAgent
└── expected.json              # golden numbers, gaps and classifications
```

The seven crates of §11 exist since T1.1, with their original code and tests. Each fixture's own tests pass (CI
checks this). The plain `//` comment at the top of each `src/lib.rs` says what is planted. It is not a doc comment,
so agents never see it, at any blindness level.

## Pre-written rebuilds

Each fixture has five, in `rebuilds/01-<what it does>/` to `rebuilds/05-.../`. Rebuild `r00` of a run replays the
first, `r01` the second, and so on. A rebuild holds the files an agent would have rewritten (`src/lib.rs`, and
`src/error.rs` for `dur`), **without tests**: `MockAgent` appends the tests of the blank crate's file, so the same
rebuild works at every blindness level and with every test split. Extraction copies only `src/` and `tests/`, so
the rebuilds never reach the blank crate.

Every rebuild passes its fixture's whole test suite (`crates/molde-cli/tests/rebuild.rs` checks this). Inside the
planted gap they differ:

| Fixture | Rebuilds |
|---------|----------|
| `slug` | non-ASCII is a separator (2, as the original), dropped, transliterated, kept as Unicode |
| `stats` | mean of the two middles (3, as the original; one panics on NaN), lower middle, upper middle |
| `dur` | overflow is an error (3, as the original), saturates, panics |
| `range` | `lo > hi`: swap, panic, return `lo` (2), as the original |
| `tight` | five ways to write checked addition, all equivalent |
| `buggy` | five correct leap-year rules; the original misses the 400-year rule |
| `overfit` | four general FizzBuzz, one that hardcodes the test inputs |

## Golden expectations

`expected.json` says what molde must find in each fixture with every test visible: per function, how many rebuilds
agree with the original of those that count, which ones overfit it, and its gaps, each with its class, the shape of its
inputs and the rebuilds that differ. It is written from what is planted (`why`), not copied from molde's output. Every
gap found must be in it, except in `stats` (`more_gaps`): `NaN`, the infinities and `-0.0` split its rebuilds in more
ways than the planted ones. Every gap listed must also get a proposed test that fails on all its rebuilds. The
`*_diff` tests in `crates/molde-cli/tests/rebuild.rs` check them.
