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

### Q4. Rebuilds are not really independent — §5.3, §5.5

N rebuilds by the same model with the same prompt tend to converge on the same implementation. This understates gaps,
and consensus means "the model's prior", not "the correct behavior". There is a tension in the prompt: surprise
detection wants *natural* implementations, gap discovery wants *diverse* ones.

*Proposal:* state the claim precisely in the README and the reports: molde measures how much the tests constrain what
an LLM would plausibly write. Consider two prompt modes (`natural`, `diverse`: "pick a different plausible
interpretation where the tests allow it") and a model mix. Measure the pairwise diversity of rebuilds and report it.
*Decide by:* T2.3.

### Q18. Some minimal inputs are far from minimal — §5.4.4, §5.6.1

In the `stats` fixture, the difference between the lower middle and the mean of the two needs an even length. proptest
shrinks a vector by removing one element at a time; from an even length that always gives an odd one, on which both
sides agree, so it stops there. The gap is right, but its input has 14 elements where `[0.0, 1.0]` would do, and the
proposed test (§5.6) inherits it: correct, and hard to read.

*Proposal:* after proptest's own shrinking, a second pass in the harness that removes pairs and halves of the elements
of collections and strings, and replaces floats with small whole numbers, keeping a step only if both sides still
differ.
*Decide by:* T7.2, before running on real crates.

## Feasibility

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

### Q17. Obfuscation changes what derives print and read — §5.1.6

The obfuscator renames the fields and variants of the crate's types, and `derive(Debug)`, `derive(Serialize)` and
`derive(Deserialize)` turn those names into text. So in an obfuscated blank crate, `{:?}` output and serialized
forms differ from the original's. A test that compares such text with a literal (kept as written) then fails for the
rebuild whatever its code, and a rebuild reads and writes another JSON than the original. The harness avoids the
second for itself (the serde fallback is off in obfuscated runs, OPEN_QUESTIONS "Choices made in T3.3 part 2"), but
the first affects visible and hidden tests.

*Proposal:* for a type that derives one of these traits, either keep its field and variant names (less obfuscation),
or add `#[serde(rename = "...")]` with the original name (which shows the original names in the source). Measure how
many tests compare `Debug` or serialized text on the benchmark crates first.
*Decide by:* T6.1 (obfuscation on by default).

## Resolved

### Q3. Weak generators produce false tightness — §5.4.1, §5.4 (calibration)

`any::<String>()` given to `parse_duration` yields `Err` on both sides almost every time, so original and rebuild
"agree".
*Decision (T3.5):* the generators are seeded with a dictionary: the crate's own literals. The calibration measured the
need. Before the dictionary, the seven fixtures calibrated at 7/8, 8/8, 2/2, 1/1, 5/6, 4/4 and 2/2 mutants caught.
`dur`'s survivor was `let mut total = 0` changed to `1`, which changes every successful parse: in 2000 generated
strings, not one was a valid duration. With the dictionary, `dur` catches 8 of 8. `slug`'s survivor is an equivalent
mutant (`pending_hyphen` starting `true` is undone by `!slug.is_empty()`), which no generator can catch.
The dictionary holds the string, character, UTF-8 byte-string and integer literals of the original's `src/`, `tests/`
and doctests, including those inside macro invocations (`assert_eq!(parse("5m"), …)`), whose tokens are read as
they are. Docs and other attributes are left out. It has at most 256 strings (the shortest) and 256 integers (the
smallest magnitudes). In the harness, strings draw from it with weight 3 out of 10: one to three literals joined,
now and then with a short token string among them. Integers draw the literals that fit their type, give or take one,
with weight 3 out of 14, and shrink toward zero by binary search like any other integer: drawn with `select`, they
only shrank toward the first literal, and the serde test's minimal refused percentage went from 51 to the literal 100.
The literals come from all the tests, hidden ones included. That is no leak: the agents never see the harness's
inputs, and the inputs are the same for every side.
*Still open:* the share of generated inputs that reach an `Ok` (or non-trivial) path in the original, reported per
function, as a second measure of the generator besides the mutants.

### Q2. Binary tightness with N=5 gives very wide intervals — §6

`tightness(f)` counts rebuilds with no divergence, so with N=5 it takes six values, and the 95% Wilson interval of 0/5
is [0, 0.43].
*Decision (T4.3), as proposed:* `tightness(f)` stays the headline, with its interval, and each function also gets a
**divergence rate**: the share of the generated inputs on which a rebuild differs from the original, averaged over
the rebuilds that count. Functions are ranked by it, then by tightness. The harness counts it (`diverging` in
`diff.json`, schema version 4). The search for divergences stops after 8 distinct ones or 32 rounds, and a rate over
the cases it ran would depend on when it stopped, so the cases left now run too, without shrinking, only to be
counted. The rate is relative to molde's generator, not to the inputs callers pass, and the report says so.

### Q5. The hidden split changes what is measured — §5.1.5, §6

*Decision (T4.3):* every report says how many tests the agents saw and what the hidden ones do; there is no second pass
with the whole suite visible, which would double the cost. The worry was that a tight suite scores lower because some
pinning tests were hidden. It mostly does not: a rebuild that differs where a hidden test pins the behavior fails that
test, so it counts as overfit and leaves `S` (T4.1). Tightness is then about implementations that pass the hidden
tests too. What the split does change:
- `overfit_rate` includes honest rebuilds that guessed wrong where the visible tests leave the behavior open. The report
  gives the evidence per rebuild (hardcoded literals, failed hidden tests), so that the two can be told apart.
- `S` is smaller, so the interval is wider.
- A hidden test counts only against the functions it names, so a divergence it pins through another function still
  lowers that function's tightness.

`hidden_ratio = 0` measures the whole suite, with the literal heuristic as the only overfit check.

### Q16. Methods with `self` keep their bodies, and so do the helpers they share with targets — §5.1.3

*Decision (T4.3):* `extract.json` lists, per target, its `leaked_helpers`: the functions whose bodies the blank crate
keeps and that the original's body uses, directly or through private helpers that were removed. That covers private
helpers shared with kept code, and also kept `pub` functions and methods, since a target can be a thin wrapper over a
method. Uses are found by name, as in the rest of blanking; a function in an impl counts only if its type is named too
(or the caller is in an impl of the same type), because many types have a `new`. The report flags these targets and
keeps them in the index. How common they are is a question for the benchmark crates.
A worse case turned up: a target whose *own* body is kept (a `const fn` that compile-time code calls). Every rebuild
has the original's code, so its tightness would be 1.0 whatever the tests say. Such targets are left out of the index.

### Q15. Serde derives behind a feature flag — §5.1.2

Many crates derive `Serialize`/`Deserialize` only under `#[cfg_attr(feature = "serde", derive(...))]`.
*Decision (T3.3 part 2):* derives behind `cfg_attr(feature = "...")` count, so such types are eligible, and
`extract.json` records the feature (`serde_feature`). When the harness builds a type through serde, it turns the
features on in its dependency on the original and on each rebuild (a rebuild keeps the manifest, so it has them).
Only a plain `feature = "..."` predicate counts; `any(...)`, `all(...)` and other predicates do not, and neither do
`Serialize` and `Deserialize` behind two different features.

### Q6. Cargo may reject several path dependencies with the same package name — §5.4

*Verified in T3.1:* it does ("two packages named `calc` in this workspace", from copies under the harness
directory). *Decision:* each copy in the harness gets the package name `molde-<id>` (`molde-orig`, `molde-r00`, ...)
and `[lib] name` set to the library name it had, so its code and its paths are unchanged; its own `[workspace]` and
lockfile are dropped. Not handled: a `links` key (two copies of a crate that links a native library would conflict)
and build scripts that read `CARGO_PKG_NAME`. None of the fixtures has either; revisit if a benchmark crate does.

### Q7. `catch_unwind` cannot catch every failure — §5.4.2

*Decision (T3.1):* every (function, rebuild) pair runs in a process of its own, and molde supervises it from outside.
Inside, each call runs in a thread with a deadline (`timeout_ms`): a panic ends the thread and is observed as `Panic`,
a call past its deadline is `Timeout` and its thread is left behind; past four hung calls the pair stops as
`aborted`. Before each call the harness writes the side and the input to a progress file, so a process that dies (a
stack overflow, an abort, `process::exit`) becomes a `crash` outcome naming the call and its input. A crash ends its
pair, not the run: other pairs are other processes. Restarting the pair after a crash, to keep looking past that
input, is left for later. *Since T3.2:* the divergences a pair printed before it died are kept, and when the rebuild's
call killed the process, that input is one more divergence, unshrunk, with the observation `crash`.

### Q10. Private helpers referenced by unit tests — §5.1.3

Decided in T1.2, as proposed, with one change: a private helper that any test references, visible or hidden, keeps
its signature with a `todo!()` body instead of being deleted. Hidden tests count too, because they run against the
rebuilds later and must still compile.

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
  whole segment. Matching semantics are defined in T1.1 (below).
- **Unknown keys are errors**, so a typo such as `max_turn` is not silently ignored.
- **Run ids** are the UTC start time, `YYYY-MM-DDTHH-MM-SSZ` (§4.1). Two runs started in the same second would
  collide; acceptable until runs can be started concurrently.
- **`molde init`** writes `molde.toml` in the current directory, refuses to overwrite it without `--force`, and only
  *warns* if cargo or a running Docker daemon is missing.

### Choices made in T1.1 where the spec was silent — §5.1.1–2

- **Which functions.** Exactly `pub` (not `pub(crate)` or narrower). Items under `#[cfg(test)]` and `#[test]`
  functions are ignored. Other `cfg` attributes are not evaluated: the item counts as present. Functions generated by
  macros are invisible to `syn` and are not selected.
- **Paths.** A free function is named by where it is declared (`crate::stats::median`). An associated function is named
  after its type's declaration, wherever the `impl` block is (`crate::geom::Point::new`). The `include`/`exclude` globs
  match this declared path. `*` matches any run of characters within one segment, and `**` matches any number of whole
  segments, including none (`crate::**::parse` matches `crate::parse`).
- **Reachability.** The harness calls targets from outside the crate, so each target also gets a *public path*: the
  shortest chain of `pub` modules and `pub use` re-exports (renames, globs and re-exports of re-exports included) from
  the crate root. Private `use` imports and macros are not followed. A selected function with no public path is
  skipped as `Unreachable`.
- **Signatures.** `async`, `unsafe` and functions with type or const parameters (on the function or its `impl`) are
  skipped. Lifetime parameters are fine.
- **Types beyond the §5.1.2 list.** Shared references to eligible types are eligible anywhere, including `&str` and
  `&[T]` (the harness owns the value and lends it). `&mut` is not: v0.1 does not observe mutation. `Box`, `Rc`,
  `PathBuf` and types from other crates are not eligible, since they are not in the list.
- **Name resolution** goes by the last path segment. A struct, enum or alias defined in the crate shadows the standard
  type with the same name unless the path starts with `std`, `core` or `alloc`. When several definitions share a name,
  all of them must be eligible. Type aliases defined in the crate are expanded, including generic ones
  (`type Result<T> = std::result::Result<T, Error>`).
- **User types.** Generic user types are not eligible, even with only lifetime parameters. "Fully public" means: the
  type has a public path, every field is `pub` (enum variant fields always are), every field type is eligible, and
  neither the type nor a variant is `#[non_exhaustive]`. A type that derives both `Serialize` and `Deserialize` only
  needs a public path. Only a plain `#[derive]` counted until T3.3, which also counts one behind
  `cfg_attr(feature = "...")` (Q15).

### Choices made in T1.2 where the spec was silent — §5.1.3–4, §7

- **Printing.** Files are parsed, changed as `syn` trees and printed with `prettyplease`. Plain comments are not part
  of the tree, so they disappear at every level, and the formatting is normalized. Inner docs, docs on public items
  and the rest follow the blindness level.
- **What is blanked.** Target bodies, trait impl bodies and also **trait default method bodies** (they are
  implementation, not interface). Methods with `self` are not targets in v0.1 and keep their bodies (see Q16).
- **Bodies that stay, so the blank crate compiles.** A function whose return type contains `impl Trait` (`todo!()` has
  type `!`, which does not implement `Iterator` and most traits). A `const fn` used where code runs at compile time:
  consts, statics, `const` blocks, array lengths, enum discriminants, const generic arguments, in the library, its
  unit tests, its integration tests or its doctests (added in T1.3). `extract` reports both (`KeptImplTrait`, `KeptConstEval`).
- **Helpers.** Any function that is not `pub` is a helper. One that code we keep uses is kept. One that only blanked
  code used is deleted, together with the `use` lines that imported it through the crate's own paths. "Uses" is
  decided by name, over-approximated: identifiers anywhere in the kept code, macro bodies included, plus words
  inside string literals (`#[serde(default = "name")]`).
- **Docs by level.** L0: none. L1 and L2: docs on items declared `pub` (whatever their module, since re-exports make
  them public API), on the fields and variants of public types, on the items of public traits and trait impls, and the
  inner docs of `pub` modules. Test code never keeps docs. `#[doc = include_str!(...)]` and other non-literal docs are
  dropped at every level. Doctests leave the docs at every level and become tests (T1.3, below).
- **Lint attributes.** Crate-level `#![deny]`, `#![forbid]` and `#![warn]` (also behind `cfg_attr`) are removed, and so is
  `[lints]` in `Cargo.toml`: blank bodies leave unused arguments, and stripped docs would trip `missing_docs`.
- **What goes in `blank/`.** `Cargo.toml` (rewritten), `Cargo.lock`, the library's module files, non-Rust data files
  next to them except Markdown, `tests/` (comments and docs stripped), the build script, and at L2 the README.
  `Cargo.toml` loses `[[bin]]`, `[[example]]` and `[[bench]]` (with `autobins`, `autoexamples`, `autobenches = false`),
  gains an empty `[workspace]` so it builds wherever the run directory is, and below L2 loses the crate's prose
  (`description`, `readme`, `keywords`, `categories`, `homepage`, `documentation`, `repository`).
- **Not handled yet.** `[package]` keys inherited from a workspace (`version.workspace = true`), and
  `include!`/`include_str!` of files outside the library directory. Crates published on crates.io have neither of the
  first; the second is rare.
- **Checked on real crates.** Besides the fixtures, 26 crates from the local cargo registry (semver, regex-syntax,
  memchr, num-traits, roxmltree, either, bitflags, ...): every one whose original builds offline also builds blanked,
  tests included wherever the original's tests build offline.

### Choices made in T1.3 where the spec was silent — §5.1.5, §5.1.4

- **Doctests become tests at every level.** Each doctest becomes a `#[test]` function in
  `tests/molde_doctests.rs`, wrapped the way rustdoc wraps it: code with `fn main` calls it (a `main` returning
  `Result` must return `Ok`), code ending in `Ok(())` runs in a function returning `Result` so `?` works,
  `should_panic` blocks get `#[should_panic]`, and `no_run` blocks are compiled but not run. The code blocks then
  leave the docs at L1 and L2 too, so the visible tests are the same at every level and comparing levels measures the
  prose alone (H3). If the file name is taken, `molde_doctests_2.rs` and so on. When the package sets
  `autotests = false` (every crate published on crates.io does), the file is registered as a `[[test]]` target.
- **What counts as a doctest** follows rustdoc: fenced blocks (```` ``` ```` or `~~~`) whose info string is empty or
  only `rust` plus rustdoc attributes. `ignore`, `compile_fail`, `test_harness` and other languages stay in the docs.
  Hidden lines (`# `) are unhidden, and the common indentation is removed the way rustdoc removes it. Docs behind
  `cfg_attr(predicate, doc = "...")` count, except under `not(...)`: crates write a block's opening fence as
  `cfg_attr(feature = "x", doc = "```")` with a `not(feature = "x")` twin that marks it `ignore`, and molde follows the
  side where the feature is on. Not looked at: indented code blocks, docs inside function bodies, and non-literal docs
  such as `#[doc = include_str!("../README.md")]`, which are dropped (T1.2), so README doctests are lost.
- **`cfg`.** A converted doctest carries the `#[cfg]` of its item, of the items and modules around it, and of the
  `cfg_attr` docs its block came from. Rustdoc only tests the docs of items that are compiled in, and an integration
  test sees the same features, so the test exists exactly when rustdoc would have run it.
- **Edition 2015.** The test file starts with `extern crate <lib>;`, which rustdoc adds to each doctest.
- **What is not converted.** A doctest whose wrapped code does not parse is left out of the split and reported as
  `unconverted_doctests`. Converted doctests are compiled together, so one that does not compile against the original
  breaks the whole file; checking the original against its own tests is the baseline's job.
- **Which tests.** Unit tests: functions with `#[test]`, `#[test_case]`, `#[rstest]` or `#[quickcheck]` (also with a
  path of at most two segments, such as `tokio::test`) anywhere in the library. Item macros whose tokens contain
  `#[test]` (`proptest!`) count as one test each, with ids like `crate::tests::proptest!#0`. Integration tests: the
  same, in every `.rs` file under `tests/`. Test ids are `crate::module::name` for unit tests,
  `tests/file.rs::module::name` for integration tests and `crate::item#n` for doctests.
- **The split.** It is done per group (unit, integration, doctest), so each group keeps its share. In a group of `n`,
  `round(hidden_ratio * n)` tests are hidden, but at least one stays visible. The tests are ranked by
  SplitMix64(`seed` XOR FNV-1a(`group:id`)) and the lowest ranks are hidden. The ranking of a test depends only on
  its own id, so adding a test rarely moves others between sides.
- **Hidden tests** are removed from their files in `blank/` (and hidden doctests never reach
  `tests/molde_doctests.rs`). `hidden_tests/manifest.json` records the seed, the ratio and, for each hidden test, its
  id, group, file, module and source text (`schema_version` 1). The tests that run the hidden tests against a rebuild
  (T4.1) will be generated from it.
- **Checked on real crates.** For 26 crates from the local cargo registry, the converted doctests were run against the
  original crate next to `cargo test --doc`: in 25 the same doctests pass (a `no_run` block is compiled but not counted
  as a test, as in rustdoc). In the last one (regex-syntax) the native doctests fail too, because the test copy lacks
  the `std` feature. Every blank crate that builds with its tests offline still builds at L0, L1 and L2.

### Choices made in T1.4 where the spec was silent — §5.1.6, §8

- **Renaming by name.** Every identifier the crate defines (modules, types, traits, variants, fields, functions,
  methods, consts, statics, `macro_rules!` names), in the library, its tests and its doctests, is renamed wherever
  that name appears, macro bodies included. The new names say only what kind of item it was: `mod_1`, `Type1`,
  `Trait1`, `Variant1`, `field_1`, `fn_1`, `CONST_1`, `macro_1`. They are numbered in the order the definitions are
  found, skipping any name already in use. Locals, parameters, generics and lifetimes keep their names.
- **What keeps its name.** Without name resolution, a name is safe to change only if no use of it can refer to
  something outside the crate. So these names are never renamed: every name std, core or alloc defines (about 3,400,
  generated from the toolchain's docs by `scripts/std-names.sh`, without arch intrinsics and SIMD); dependency
  names; names after a path that starts outside the crate (`serde::de::Visitor`, `T::make`, `<T as Tr>::f`) or inside
  a `use dep::{...}` group; the items of impls of traits the crate does not define; every word of every string
  literal other than docs; keywords, macro fragment specifiers and `cfg` names. The string rule keeps behavior:
  `Debug` output, serde field names and inline format arguments (`"{x}"`) turn names into text. The price is that
  common names stay (`ParseError`, `Empty`, `parse`, `new`, `error`), and so do the names a crate's messages use.
- **The crate** is renamed `target_crate` where its name is a path's first segment, or follows `extern crate` or
  `use`. `Cargo.toml` gets that name and version `0.0.0`, and loses the crate's prose at every level (`description`,
  `repository`, ...), with `authors`, `metadata`, `include`, `exclude` and `default-run`. The root package in
  `Cargo.lock` changes the same way. Crate-level `#![doc(...)]` goes (`html_root_url` names the crate).
- **Files.** Module files move to the standard layout under their new names (a `mod.rs` stays one), and `#[path]`
  goes. Integration test targets become `tests/test1.rs`, `tests/test2/main.rs`, ..., and `[[test]]` entries follow.
  Data files keep their paths; `include!`, `include_str!` and `include_bytes!` of a literal path are rewritten to
  reach the same file from the new place.
- **Docs and README** (L1, L2) are rewritten word by word with the same map, so intra-doc links still match. The
  prose still says what the crate does: obfuscation hides names, not the domain. It is meant for L0, as in the
  benchmark (T7.2).
- **The rename map** (`RenameMap`: crate name, identifiers, moved files) is returned with the blank crate, for
  `extract.json` in the run directory; it never goes in `blank/`. Targets, changes and test ids keep the original
  names; `RenameMap::path` translates them. In `hidden_tests/manifest.json`, `obfuscated` is set and each hidden
  test's file, module and source use the new names, so T4.1 can put them in a rebuild as they are.
- **`obfuscate = "auto"`** counts as off in `extract` itself. Deciding it needs to know whether the crate is the
  user's own and what the memorization probe (§8) found, which belongs to the command that runs the extraction.
- **Known gaps.** A name the crate defines that a dependency also uses through method or field syntax
  (`x.name()` on a dependency's type) would be renamed at that call too; nothing in std can cause this, and none of
  the crates checked hit it. Names inside `stringify!` and `env!("CARGO_PKG_NAME")` change their text. Items that
  macros generate are not seen as definitions, so they keep their names.
- **Checked on real crates.** The 20 crates whose blank crates build offline with their tests (T1.3) also build
  obfuscated at L0, L1 and L2, tests included. With no function selected (only trait impls blanked), 19 of them pass
  and fail the same number of tests with and without obfuscation. In the last, data-encoding, the doctest binary
  aborts in both (a blanked `Drop` panics while unwinding), and how many tests ran before the abort depends on their
  order, which the new names change.

### Choices made in T2.1 where the spec was silent — §5.2, ADR-003

- **Nothing from the host is mounted.** Files enter and leave a sandbox as tar streams through `docker cp`: the
  blank crate in, the workspace out. A sandbox therefore holds exactly what molde copied into it, and it works
  the same with any Docker host. Bind mounts would not: Docker Desktop and colima run containers in a VM that sees
  only some host directories (colima: the home directory, not `$TMPDIR`), and building on such a mount is slow.
  Anonymous volumes hold the workspace (`/work`), the build output (`/target`) and `CARGO_HOME`. Each container
  has its own, and they are removed with it.
- **The image** is `rust:<host version>-slim` plus a user `molde` (uid 1000) and those directories, built once per
  Rust version and tagged with a hash of its Dockerfile. Its base's registry digest is available for `run.json`.
  `cargo` runs with `CARGO_TARGET_DIR=/target`, so the workspace stays sources only and the export never copies
  build output.
- **Vendored dependencies** are made by `cargo vendor` on the host, into a directory the caller chooses, and then
  copied into a named Docker volume that every sandbox of a run mounts read-only at `/vendor`. The configuration
  `cargo vendor` prints is rewritten to point there, with `net.offline = true`, and placed in `CARGO_HOME`.
  `cargo vendor` writes a `Cargo.lock` into the crate if it has none, so it runs before the first copy. A path
  dependency outside the crate is not vendored and does not build in a sandbox.
- **Limits.** Defaults: 2 CPUs, 4 GiB of memory without swap, 512 processes, a 512 MiB `/tmp` in memory, the last
  1 MiB of each command's stdout and stderr, and 256 MiB out of the workspace. A process that goes over the memory
  limit is killed (exit code 137) and the sandbox goes on.
- **Timeouts.** Each command has its own timeout (`timeout(1)` inside the container, with a host-side backstop that
  stops the container 10 s later), and the sandbox has a wall-clock budget (`rebuild.max_wall_secs`). A command
  never runs past the budget. When the budget runs out the container is stopped and every later command returns
  `Expired`; files can still be read and exported. The per-iteration `cargo test` timeout has no key in `molde.toml`
  yet; the agents (T2.2–T2.4) choose it.
- **No process outlives its command.** A fork bomb or a `setsid` daemon would survive a timeout, keep the process
  limit full and run alongside the next command. So the container restarts after every command (about 0.3 s):
  files in `/work`, `/target` and `CARGO_HOME` persist, `/tmp` and processes do not.
- **What comes out** was written by an agent. Only regular files and directories are unpacked, never over an
  existing file, and only inside the destination; links are skipped and reported.
- **The tests that prove it** (`crates/molde-sandbox/tests/docker.rs`) need a running Docker daemon and pull the
  image once, so they are `#[ignore]`d in `cargo test` and run in their own CI job with `-- --ignored`. They check
  from inside a sandbox: an unprivileged user without capabilities, a read-only root and toolchain, only the
  loopback interface and no route out, no host environment variable, vendored builds that work offline while an
  unvendored dependency fails; that neither the hidden tests' names, nor lines removed from the original source,
  nor a sentinel file in `hidden_tests/` appear anywhere in the container's filesystem; that a hang, a fork bomb, a
  detached process and a memory hog are contained; that the wall-clock budget stops the sandbox; that two
  sandboxes share neither files nor build output; and that links are not followed out on export.
- **Not in T2.1.** The rebuild sandbox for `ClaudeCodeAgent`, with an egress proxy, is part of T2.3. The `bwrap`
  backend is not built yet; `none` arrived in T2.2.
- **Checked on real crates.** Each of the 26 blank crates of T1.3 had its dependencies vendored and its tests
  compiled (`cargo test --no-run`) in a sandbox. The same 20 crates as on the host build, with up to 9 vendored
  packages each. The other 6 fail in the sandbox exactly as on the host: their published packages lack
  dev-dependencies their tests use, or need the `std` feature.

### Choices made in T2.2 where the spec was silent — §5.3, §10, §11

- **`molde extract` is wired here.** `molde rebuild` needs a run to work on, and no task wired the extraction into
  the CLI. `molde extract` creates the run directory with `run.json`, `blank/`, `hidden_tests/` and `extract.json`
  (targets with their skip reasons, what blanking changed, the test split and the rename map, with a schema
  version). `obfuscate = "auto"` still counts as off: the probe that decides it is T6.1.
- **`molde rebuild`** works on the latest run, or the one `--run` names, with the configuration in its `run.json`,
  so extraction and rebuilds always agree. It refuses a run that already has rebuilds: they are cached artifacts,
  and a new attempt is a new run. Rebuild `rNN` uses agent `NN mod len(agents)` and gets its own seed
  (`seed + NN`). Rebuilds run one after another; running them in parallel is a later optimization.
- **Where results go.** Each rebuild's source is exported into `rebuilds/rNN/`, the crate root the harness will
  depend on (§5.4), with `molde-rebuild.json` next to `Cargo.toml`: status, agent, turns, tokens, cost, wall time
  and a short summary. `run.json` gains the rebuild records as they finish, and a `sandbox` record (backend, image
  tag, base image and its digest). The Docker backend vendors the blank crate's dependencies into `vendor/` in the
  run directory.
- **molde verifies every rebuild itself**, whatever the agent reports: `cargo test --no-run` decides
  `did_not_compile`, then `cargo test` decides `passed_visible` or `failed_visible`; running out of time is
  `timeout`. Agents report `budget_exhausted` themselves. Whether an agent changed the visible tests is not checked
  yet: the instructions forbid it, and comparing the rebuild's tests with the blank crate's is left for T2.3, where
  a real agent could do it.
- **The `none` backend** is `Sandbox::local`: a temporary copy on the host, an environment cut down to what finds
  the toolchain, offline Cargo, and the same timeouts, with the command's process group killed when it ends. It
  isolates nothing. With it, `molde rebuild` refuses any agent but the mock unless `--allow-unsandboxed` is given,
  and it always prints a warning (ADR-003).
- **Pre-written rebuilds** live in `<target>/rebuilds/<name>/`, which extraction never copies (it copies `src/` and
  `tests/` only). Rebuild `rNN` replays the `NN`-th in name order; asking for more rebuilds than exist is an error,
  not a repetition. A pre-written rebuild holds the files an agent would rewrite, without tests: the mock appends
  the tests of the workspace's file, so the same rebuild fits every blindness level and every split. It cannot fit
  an obfuscated crate, so `molde rebuild` refuses the mock when the run is obfuscated.
- **The fixtures' rebuilds** (5 each) pass each fixture's whole test suite, which the end-to-end tests check with
  every test visible. On inputs inside the planted gaps they differ as §11 asks: `slug` keeps the separator rule in
  2 rebuilds, and drops, transliterates or keeps non-ASCII letters in the others; `stats` averages the two middles
  in 3 and takes the lower or the upper one in the others (one of the averaging rebuilds also panics on NaN); `dur`
  returns an error on overflow in 3, saturates in 1 and panics in 1; `range` swaps, panics, returns `lo` twice, or
  agrees with the original for `lo > hi`; every `tight` rebuild agrees with the original; every `buggy` rebuild
  applies the 400-year rule that the original misses; one `overfit` rebuild hardcodes the test inputs.

### T2.3 in progress: what is built and verified so far — ADR-003

- **Built:** `EgressProxy` (an internal Docker network whose only way out is tinyproxy, allowing `CONNECT` to
  port 443 of listed hosts), `Network::Egress` on `SandboxSpec`, `Sandbox::exec_env` (per-command environment;
  values travel through the `docker` CLI's environment, never its command line), `SandboxImage::derive`,
  `ClaudeCodeAgent` (Claude Code pinned at 2.1.347 in a derived image), and `restore`, which puts back the tests
  and everything outside `src/` an agent changed before molde verifies. `molde rebuild` wires it up; claude-code
  requires the docker backend, even with `--allow-unsandboxed`.
- **ADR-003 facts, checked with Claude Code 2.1.347 and an invalid credential:** (1) the CLI honors
  `HTTPS_PROXY` and contacts only `api.anthropic.com`; (3) both `ANTHROPIC_API_KEY` and `CLAUDE_CODE_OAUTH_TOKEN`
  are read from the environment and go only to the API host, and the CLI runs with a read-only root filesystem;
  (4) `--output-format json` reports `num_turns`, `total_cost_usd`, `usage` and `api_error_status`. The flags used
  (`--tools`, `--allowedTools`, `--permission-mode dontAsk`, `--max-turns` (not in `--help`), `--max-budget-usd`,
  `--setting-sources ""`, `--strict-mcp-config`, `--disable-slash-commands`, `--no-session-persistence`) are
  accepted.
- **Still to verify with a real credential before T2.3 closes:** (2) that the tool restriction holds in a real
  session; the `subtype`/`terminal_reason` values for the turn and budget limits; a real rebuild of a fixture,
  with its cost. `molde cost` (Q12) is not done.

### Choices made in T2.4 where the spec was silent — §5.3, §9, ADR-003

- **Anthropic only.** §5.3 says "Anthropic first, OpenAI-compatible second", and T2.4 names Anthropic.
  `api:anthropic:<model>` works; `api:openai:<model>` is still refused as not implemented.
- **Raw HTTP.** There is no official Anthropic SDK for Rust, so `ApiAgent` calls `POST /v1/messages` itself
  (`ureq`, rustls), with `anthropic-version: 2026-10-21`. The credential is `ANTHROPIC_API_KEY`, or
  `ANTHROPIC_AUTH_TOKEN` as a bearer token; `ANTHROPIC_BASE_URL` moves the endpoint. A Claude subscription token
  (`CLAUDE_CODE_OAUTH_TOKEN`) is for Claude Code and does not work here. 429, 5xx and 529 are retried twice,
  honoring `retry-after`. A refused credential, or any API error on the first turn, stops `molde rebuild`, since every
  rebuild would fail the same way; a failure after the first turn ends that rebuild only, with the reason in its
  summary.
- **Tools.** The model gets five custom tools with strict schemas: `list_files`, `read_file`, `write_file`,
  `edit_file` (replace one exact occurrence) and `cargo` (`build`, `check` or `test`, with extra arguments, except
  `+toolchain`, `--config`, `-Z`, `--manifest-path` and `--target-dir`). It may write only `.rs` files under `src/`;
  other calls get an error back and the loop goes on. molde runs every call in the rebuild sandbox, which has no
  network, and still runs `restore` afterwards, because a source file's own tests could be edited. Cargo's output is
  cut to 8 KiB of stderr and 8 KiB of stdout, keeping the start and the end of each.
- **The hard cost stop.** molde prices every response from its `usage` (input, cache writes, cache reads, output)
  with a price table dated 2026-11-03. Before each request it bounds the cost: the prompt priced as if all of it were
  written to the cache, plus `max_tokens` of output, and `max_tokens` is cut to what the rest of `max_cost_usd` pays
  for (at most 16,000, since requests are not streamed). Below 1,024 affordable output tokens, it sends nothing more
  and the rebuild is `budget_exhausted`. The prompt's size is estimated as the previous response's prompt and output
  plus one token per two bytes added since, which overestimates for code and prose. A model with no entry in the
  table is refused (`ApiAgent::with_price` takes a price by hand), since the stop could not be enforced. The turn
  limit counts requests. `max_tokens` in `RebuildTask` (unused by the config so far) caps prompt plus output tokens
  over the rebuild.
- **Request settings.** Every rebuild starts from an empty conversation. Responses go back unchanged, thinking blocks
  included. The conversation is cached with top-level `cache_control`. `thinking` is left out (adaptive by default on
  current models); `effort` is `high` on models that take it; no `temperature` or seed is sent (API version
  2026-10-21 rejects sampling parameters), so the per-rebuild seed is unused and independence rests on separate
  conversations.
- **Refusals are outcomes, with no fallback model.** The API can answer `stop_reason: "refusal"`, and can retry on
  another model when asked to (`fallbacks`). molde does not ask: a rebuild written by another model than the one
  configured would be misattributed in the report. A refusal ends the rebuild, and its summary says so; the summary
  also notes if the API reports another model than the one requested.
- **Still to verify with a real credential** (with T2.3's checks): one real rebuild of a fixture, with its cost
  compared to the console's, and that requests with `effort` and top-level `cache_control` are accepted as sent.
  The path to the API is checked with an invalid key (an ignored test): TLS, headers and the 401 handling.

### Choices made in T3.1 where the spec was silent — §5.4, ADR-002

- **Signatures in `extract.json`.** Each eligible target gets `signature`: its argument and result types in a small
  model (primitives, `String`, `str`, slices, references, `Vec`, `Option`, `Result`, tuples, arrays, the four maps
  and sets, and crate types by public path), with aliases expanded. `molde diff` reads it instead of parsing the
  crate again. An eligible type that cannot be modeled (an array length that is not a literal, two types with the
  same name) gets `signature_error` instead.
- **What T3.1 exercises:** targets whose types are all standard. A function that uses a crate type is skipped with
  "supported from T3.3" (so the `dur` fixture waits), as is one with a reference inside another type in an argument
  (`Option<&str>`, `Vec<&str>`). References at the top of an argument (`&str`, `&[T]`, `&T`) are generated as owned
  values and lent. A result may borrow from the arguments.
- **The original** is copied into `original/` in the run directory at extraction (`src/`, the build script, the
  lockfile, the manifest made standalone), so the harness compares against the code that was extracted. A run made
  before T3.1 copies the target as it is at `molde diff` time, with a warning.
- **The harness directory is self-contained**: `harness/crates/orig` and `harness/crates/rNN` are copies, so the whole
  directory is the sandbox's workspace. Each copy is renamed `molde-<id>` (Q6).
- **Profile:** the dev profile at `opt-level = 1`. Overflow checks and debug assertions stay on, as when the visible
  tests ran: an original that panics on overflow and a rebuild that wraps are a divergence.
- **Observations and comparison.** A returned value is rendered as canonical text (a trait in the harness, `Debug`
  for leaves, hash maps and sets sorted by their text) and compared as text. So every `NaN` equals every other, and
  `-0.0` differs from `0.0`; the float normalizers of T3.4 relax this. Two panics agree whatever their messages; two
  timeouts agree.
- **One property per pair, as ADR-002 says, without shrinking yet** (`max_shrink_iters = 0`): the first divergence
  found is reported. The generator is seeded per pair from the run's seed, the function path and the rebuild id
  (FNV-1a, then SplitMix64 into ChaCha's 32 bytes), so a pair finds the same input every time.
- **Output:** `diff.json`, a schema-versioned report with each target's skip reason or its pairs (cases run, hung
  calls, and `agree`, `diverge` with the input and both observations, `crash` or `aborted`). `divergences.jsonl`
  comes with shrinking in T3.2. Only rebuilds that passed their visible tests take part.
- **Execution sandbox.** With Docker, the harness's dependencies (proptest and the crate's) are vendored on the host
  into `harness-vendor/` and mounted read-only, and the container has no network. With `none`, `cargo fetch` runs
  on the host first. The local backend now reports a process killed by a signal as exit code 128 + signal, as the
  sandbox's contract says and as Docker does; before, it was reported as a timeout.

### Choices made in T3.2 where the spec was silent — §5.4, ADR-002

- **Several divergences per pair.** A search runs until a divergence or the end of the pair's cases; proptest shrinks
  the input (at most 1,024 steps), and the search starts again with a new generator, derived from the pair's seed
  and the search's number, on the cases left. A pair stops at 8 distinct divergences or 32 searches. Divergences are
  told apart by their minimal input's `Debug` text; grouping inputs that show the same behavior is classification's
  job (§5.5). When divergences are everywhere, the 32 searches end the pair before its cases are spent: `cases` says
  how many ran.
- **The minimal input is run again** on both sides, and its own observations are recorded. If it agrees on the second
  run, it is not reported: that is nondeterminism, for calibration (T3.5) to find.
- **Hangs are not shrunk.** A divergence where a call timed out is recorded as found (`shrunk: false`), and ends the
  pair: each further attempt could leave another thread behind. While shrinking any other divergence, an input that
  hangs counts as not diverging.
- **Inputs as JSON.** The harness writes each input as `Debug` text and as JSON, with its own small trait for the
  standard types, so neither the harness nor the target needs serde: `()` and `None` are `null`, `Some(v)` is `v`,
  `Ok`/`Err` are `{"Ok": v}`/`{"Err": e}`, tuples and arrays are arrays, maps are arrays of `[key, value]` pairs
  (keys need not be strings), hash maps and sets are sorted, and `NaN`, `inf`, `-inf` are strings. Crate types get
  their JSON in T3.3.
- **Streaming.** The harness prints each divergence as a line as soon as it is found, then a summary line (cases,
  hung calls, and `end`: `completed`, `crash` or `aborted`). The progress file also holds the counts so far, the
  input's JSON and, before the rebuild's call, the original's observation, so a crash loses nothing.
- **Outputs.** `divergences.jsonl` has one line per divergence: `function`, `rebuild`, the pair's `seed` (running
  the pair again with it finds the same divergences), `input`, `input_json`, `original`, `rebuilt` and `shrunk`.
  `diff.json` (schema version 2) counts each pair's divergences and records how it ended; a pair "diverges" when it
  has at least one. A crash of the original ends the pair without a divergence: the rebuild was never called on
  that input.

### Choices made in T3.3 part 1 where the spec was silent — §5.4

- **Type definitions in `extract.json`.** `types` lists every struct and enum of the crate that an eligible
  signature reaches, directly or through fields, by public path: its name, whether it is fully public (every field
  `pub`, no `#[non_exhaustive]`), whether it derives serde (not behind `cfg_attr`), and its fields in the same type
  model as signatures (or why they cannot be modeled). Runs extracted before T3.3 have no `types`; their targets
  that use crate types are skipped, saying so.
- **Mirrors, not the original's values.** The spec has strategies build `orig::T` and convert it to `rK::T`. Proptest
  needs `Clone` and `Debug` on what it generates, which crate types often lack. So each crate type gets a *mirror* in
  the harness, a local type of the same shape (`struct U0(i32, Vec<U1>)`, `enum U1 { V0(), V1(String) }`) with
  `Clone`; strategies generate mirrors, and each side, the original included, builds its own value from the mirror
  with a generated structural conversion (`orig_u0`, `r00_u0`). Both sides get the same value, field by field.
- **Observation of crate types.** A result is compared as canonical text, so each side's crate types get the
  harness's `Observe`, written as `derive(Debug)` would print them, with the original's names: an obfuscated rebuild
  (its type, field and variant names taken from the rename map) renders its values as the original does. Mirrors
  get `Observe`, `Debug` (the input's text) and `Json` (serde's default externally tagged form).
- **Recursion.** There is no `Box` in the model, so a type can contain itself only through a collection. Strategies
  take a depth (at most 3, `MAX_DEPTH`): at depth 0 a collection of crate types is empty. Maps and sets of crate
  types are generated as vectors of pairs or items (mirrors are neither hashable nor ordered) and collected on each
  side, so they need the side's `Hash`/`Ord`, which a signature that uses them already requires.
- **Skipped:** enums without variants (no values) and types with a reference in a field. Types that are not fully
  public or are `#[non_exhaustive]` go through serde from part 2.
- **Strings for parsers.** Random characters almost never put 20 digits in a row, so `dur`'s overflow gap went
  unseen. String strategies now also draw from a *token* generator: runs of up to 24 digits, letters, punctuation
  and spaces. This found a difference in the `dur` fixture itself: the rebuild `01-checked` read a number that
  overflows `u64` only at its unit, so `"20000000000000000000"` (no unit) gave `MissingUnit` where the original
  gives `Overflow`. The rebuild is fixed to match the original, as `fixtures/README.md` says it does.

### Choices made in T3.3 part 2 where the spec was silent — §5.4

- **When serde is used.** A type is built field by field when it is fully public (part 1), and through serde (the
  fallback) when it is not but derives both traits. Neither: the target is skipped, saying why.
- **Generation still goes through mirrors.** The spec converts `orig::T` to `rK::T` by a JSON round trip, but the
  original's value cannot be generated either. So the mirror is written as JSON in the form serde's derives read
  (externally tagged enums, a newtype as its field, maps as objects with their keys as strings), and each side, the
  original included, deserializes it. Strategies keep only the values the original's `Deserialize` accepts
  (`prop_filter`), so a type that checks its values (`try_from`, a custom impl) gets valid ones. If the original
  refuses almost everything (proptest's 65,536 local rejects), the pair ends `aborted` and says so.
- **Serde's names.** `extract.json` records, for each field and variant, the name serde reads when it differs:
  `rename` (its `deserialize` name, for `rename(serialize, deserialize)`), the container's `rename_all`, and an
  enum's `rename_all_fields`, with serde's eight rules. Other serde attributes are not followed: `skip` and `default`
  work as they are, `tag`, `untagged`, `flatten`, `transparent` or `with` usually make every value refused, and the
  pair says so (above).
- **A rebuild that refuses a value** the original accepted panics while building it: a divergence (`Value` against
  `Panic`), with the input that shows it.
- **Observation.** A value of a type built through serde is observed as its `Serialize` output, as JSON with object
  keys sorted. serde_json writes `NaN` and the infinities as `null`, so for these types they cannot be told apart.
  A `Serialize` that fails is observed as the error's text.
- **Dependencies.** Only a harness with such types depends on `serde` and `serde_json` (`"1"`, resolved like the
  crate's own), and gets `serde_support.rs`.
- **Obfuscated runs** skip targets that need the fallback: an obfuscated rebuild's derives read and write other
  names, so the mirror's JSON would not fit it (Q17).

### Choices made in T3.4 where the spec was silent — §5.4.3

- **Observations are trees.** The harness's `Observe` builds a small tree (text leaves, floats, lists, tuples, sets,
  maps, `Option`, `Result`, the crate's structs and variants, serde JSON) instead of text. Its canonical text is the
  same as before, and without normalizers two values agree exactly when their text is equal, so results without
  `[diff.normalize]` do not change. With normalizers, the trees are compared.
- **Floats** (`float_ulps` or `float_epsilon`): every NaN agrees with every other, `-0.0` with `0.0`, and an
  infinity only with the same infinity (the largest finite float is one ULP from it, but overflowing or not is a
  real difference). ULPs are counted in the value's own width (`f32` or `f64`); `float_ulps = 0` relaxes only the
  zeros. Floats inside a type observed through serde are compared as JSON text, without tolerance.
- **`unordered`** compares lists (vectors, slices, arrays, at any depth) as multisets, each item matched once with an
  agreeing item. Tuples and the fields of structs keep their order. Sets and maps are always compared as multisets
  once a normalizer is on, since a float tolerance can reorder items that their text sorted.
- **`err_variant_only`**: two `Err`s agree when their values are the same variant of an enum of the crate (for a type
  observed through serde, the JSON string or the only key of the object), whatever they hold. Errors that are not
  enums (`String`, a struct) agree with each other: the `Err` is the only "variant" there is. `Ok` values are still
  compared.
- **`compare_panic_messages`** compares the messages of two panics; a panic whose payload is not a string has no
  message, which matches only another such panic.
- **Which configuration.** `molde diff` reads `[diff]` (budget, sizes, normalizers) from `molde.toml` as it is when
  it runs, not from the run's `run.json`, so a normalizer added after looking at the divergences applies without new
  rebuilds. `diff.json` records each target's normalizers (`normalize`, when not the default) next to the budget.
  Keys are function paths, the defining path or the public one; a key that names no exercised function is a
  warning.
- **Floats are generated with NaN and the infinities.** `any::<f64>()` in proptest leaves them out, so the `stats`
  rebuild that panics on NaN was only found through `-0.0`. Float strategies now draw from proptest's full float
  range (NaN and infinities included), whole numbers from -100 to 100, and values between -1000 and 1000.

### Choices made in T3.5 where the spec was silent — §5.4 (self-calibration), §10, §12

- **`molde calibrate [--run <id>]`** works on a run after `molde extract`, with no rebuilds needed: the calibration is
  about the original and the harness alone. Like `molde diff`, it takes `[diff]` (budget, sizes, normalizers) and
  `[calibrate]` from `molde.toml` as it is when it runs. It writes `calibration.json` in the run directory, and the
  mutant crate and its harness under `calibration/`. Exit code 3 when a function is nondeterministic or its generator
  weak; skipped functions and functions with no mutant do not fail it.
- **Identity.** The original against a verbatim copy of it (`c00`), with the full budget and the same seed scheme as
  `molde diff`. Any divergence makes the function `nondeterministic`, and its mutants are not run.
- **Sensitivity: mutant schemata.** All the mutants live in one copy of the crate, compiled once: a mutated expression
  `e` becomes `(if crate::__molde_mutants::is(N) { e' } else { e })`, and the harness turns mutant `N` on (an atomic)
  before each call. Each mutant is a pair `mNNN` of the harness, run until its first divergence (a 7th harness
  argument, the maximum number of divergences). A mutant is caught when some input makes it diverge from the
  original, survives when the whole budget ran without one, and is unknown otherwise (the pair hung or died).
- **Operators.** Comparisons (`<`/`<=`, `>`/`>=`, `==`/`!=`), `&&`/`||`, `if c` to `if !(c)` (not `if let`), integer
  literals one step toward zero (`0` to `1`), `true`/`false`, `+`/`-` and `*`/`/` (and their `=` forms), `..`/`..=`, a
  `!` or a unary `-` removed, and method mirrors (`max`/`min`, `checked_add`/`checked_sub` and the other `_add`/`_sub`
  pairs, `starts_with`/`ends_with`, `strip_prefix`/`strip_suffix`, `trim_start`/`trim_end`, `first`/`last`,
  `find`/`rfind`, `split_first`/`split_last`). Patterns, types, array lengths, generic arguments, nested items, macro
  arguments, `const` blocks and `const fn` bodies are not mutated. Without the last five groups, `range` and `tight`
  had no mutant at all.
- **Mutants that do not compile are dropped.** The types are not known when mutating, so `String + &str` becomes
  `String - &str`. The harness is built with `--message-format=short`; each error in the mutant crate is mapped to
  the innermost switch around it, those mutants are left out (the others keep their ids, and the harness keeps their
  entries), and the crate is built again, at most 4 more times. An error outside every switch fails the calibration.
  `calibration.json` counts the dropped mutants per function (`dropped`).
- **How many, and how many must be caught.** `[calibrate] mutants_per_fn = 8`, chosen by the run's seed among a
  function's places when it has more; `min_kill_rate = 0.5`. A function at or above it is `calibrated`, below it
  `weak`; with no mutant, `unmeasured`. On the fixtures every function is at 5/6 or above, and the one survivor left
  is an equivalent mutant (Q3), so 0.5 flags a generator that misses half of the simple mutants, not one that misses
  an equivalent one.
- **Lints are capped** (`--cap-lints=warn`, passed as `--config build.rustflags=…` to both `cargo build` and
  `cargo run`, so `run` does not build again) in every harness, `molde diff` included: a crate's `#![deny(...)]` must
  not stop the harness over a lint in a mutant, or in a newer toolchain.
- **Not yet:** SPEC §5.4 also runs the calibration at the start of `molde run`, which comes with that command (M5).
  Excluding or normalizing nondeterministic functions automatically is left to the user for now (`[diff.normalize]`
  or `[target] exclude`).

### Choices made in T4.1 where the spec was silent — §5.5 (overfit), §6

- **`molde classify [--run <id>]`** does overfit detection for now; T4.2 adds the gaps to the same command. It works on
  the successful rebuilds of a run and writes `overfit.json` (`schema_version` 1): per rebuild, how its hidden tests
  went, which targets hardcode test literals and with which literals, and the verdict `overfit`, the targets it
  overfits. The copies the hidden tests ran in stay under `overfit/`, for inspection.
- **Overfit is per rebuild and target**, as §6 needs it (`overfit_rate` per function, `S` = non-overfit rebuilds). A
  failed hidden test makes the rebuild overfit the targets the test names (an associated function counts when its self
  type is named too); a test that names none, through a helper or a macro, counts against every target.
- **Hidden tests** are put back into a copy of the rebuild, in their file and inline modules, as text inserted before
  the module's closing brace (the agent's code is not reprinted). Missing modules are created with `use super::*;`,
  and missing test files are created, registered as `[[test]]` when the crate has `autotests = false`, with
  `extern crate` in edition 2015. The copy runs in an offline execution sandbox (ADR-003): first
  `cargo test --no-run`, then `cargo test --no-fail-fast` with stderr into stdout, so that each `test ... ok` line
  follows the `Running` line of its binary. A hidden test is found by binary and full name (file module path, inline
  modules, function name; every `fn` inside a test macro), or by a unique suffix when `#[path]` breaks the file path.
  - **Failed** and **timed out** (the run hit its timeout before reporting the test) count as failures. **Ignored**,
    and **not found** in the output, do not.
  - If the hidden tests do not compile against a rebuild, that rebuild gets no evidence from them (`did_not_compile`,
    with Cargo's errors). A private helper they need keeps its signature in the blank crate (Q10), so this should
    not happen; a warning says so when it happens for every rebuild.
  - **No baseline on the original.** The original copy has no `tests/` and runs its doctests natively, and under
    obfuscation its names differ, so it cannot run the same assembled tests. The hidden tests are the target's own
    and are assumed to pass on it; a warning names any hidden test that every rebuild fails (from two rebuilds up).
- **The literal heuristic.** The literals of the visible tests are all the literals in the blank crate's test code
  (`#[cfg(test)]` and `#[test]` items in `src/`, everything in `tests/`, macro arguments included; docs and `cfg`
  attributes excluded). In each function of a rebuild outside test code, an *input* is a parameter, seen through `&`,
  `*`, parentheses, a cast, a field, an index or a method call without arguments. The literals an input meets are
  those in the patterns of a `match` on it (or on a tuple with it, element by element) and of `matches!`, on the other
  side of `==` or `!=`, and in `[a, b].contains(&input)`. Ranges are rules, not answers, and do not count; nor do
  trivial values (-1 to 2, 0.0 and ±1.0, empty strings). A target **hardcodes** when 3 distinct visible-test literals
  meet its inputs, in its body or in the functions it calls (by name, transitively; other targets are judged on
  their own). On the fixtures, it catches the hardcoded FizzBuzz (6 literals) and nothing else; the general
  FizzBuzz rebuilds match on `(n % 3, n % 5)`, which is not an input. A function whose spec is a table looks the
  same; the report lists the literals so that a reader can judge.
- **The overfit fixture's hardcoded rebuild passes its hidden test**: it hardcodes the inputs of the whole suite, and
  the hidden one (`plain_numbers`, inputs 1 and 7) falls into its `_ => n.to_string()` arm. The literal heuristic
  catches it. The hidden-test path is tested on a crate written by the test, with a rebuild that special-cases
  exactly the hidden inputs.

### Choices made in T4.2 where the spec was silent — §5.5 (classes and clustering)

- **Evaluating every rebuild on every divergent input happens in `molde diff`**, right after each function's pairs,
  while the harness is built and its sandbox alive. The results are `evaluations.jsonl`, one line per distinct input:
  what the original and each rebuild did, and which of them agree under the function's normalizers (`group`).
  `molde classify` then runs no code for the gaps, so trying another `consensus_k` is instant; it reads
  `[classify]` from `molde.toml` as it is when it runs, like `[diff]`. Without a `molde diff`, it does overfit only and
  says so. `diff.json` is at `schema_version` 3; `molde classify` refuses another version.
- **Inputs are saved without loss** (`replay` in `divergences.jsonl`), because `input_json` is made to be read: it
  drops a NaN's sign, cannot tell `None` from `Some(None)`, and JSON readers round `u128`. The harness saves and loads
  the generated value (the mirror, for the crate's types), so an evaluation gets the input the pair had.
- **One process per function, while nothing goes wrong.** After an input where a call did not return, the next one
  starts in a new process, away from the thread left behind. A call that kills the process is that side's outcome
  (`crash`), and the input runs again without that side. All crashes on an input are one group.
- **Classes**, over the rebuilds that do not overfit the function (`n` of them, `consensus_k` resolved with that `n`):
  - *Surprise*: a group of at least `consensus_k` rebuilds that does not agree with the original.
  - *Isolated*: exactly one rebuild differs from the original.
  - *Ambiguity*: everything else, that is, two or more rebuilds differ from the original without a consensus. The
    spec asks for "≥2 groups and none reaches consensus", which leaves two cases without a class: most rebuilds agree
    with the original but two or more do not (possible from `n` = 6), and the rebuilds all agree against the original
    but are fewer than `consensus_k` (`n` = 2). In both, the tests allow two behaviors, counting the original's.
  - With fewer than 3 rebuilds left, `"auto"` can never call a surprise. `molde classify` says so.
- **Set aside**, counted per function in `gaps.json` and never turned into gaps: inputs on which only overfit rebuilds
  differ, inputs on which no rebuild differs when run again (nondeterminism, or a call near its deadline), and inputs
  that some side could not be evaluated on.
- **Clustering.** Two inputs can be one gap only with the same *pattern*: the same class, the same kind of outcome in
  the original, and the same rebuilds differing from it, each with the same kind of outcome (a value, `Ok`, `Err`,
  `Some`, `None`, a panic, a timeout, a crash). Which rebuilds differ says more about the cause than the input does.
- **Shape.** The features of an input, anywhere inside it: empty, negative, non-ASCII, boundary (a type's MIN or MAX),
  infinite, NaN. Zero and lengths other than empty are not features: shrinking leads to them whatever the cause. Within
  a pattern, an input joins a gap whose features it contains: the pattern shows without the extra ones, so they are
  not the cause. So `(0, 0, -1)` and `(0, 0, i64::MIN)` are one gap, and an empty string and an `é` are two.
- **A gap's input** is the one with the fewest features, then shrunk before unshrunk, then the shortest. Gaps are
  numbered `g00`, `g01`... across the run, per function: surprises first, then ambiguities, then isolated, and the ones
  with more inputs first.

### Choices made in T4.3 where the spec was silent — §5.7, §6

- **`molde report [--run <id>] [--format md|json]`** writes `report.json` (`schema_version` 1) and `report.md` in the
  run directory and prints the terminal summary, or one of the two documents with `--format`. It runs no code: it reads
  `run.json`, `extract.json`, `diff.json`, `overfit.json`, `gaps.json` and `calibration.json`. It needs a
  `molde classify` made after the last `molde diff`, and both commands delete the report they make stale.
- **`S`** is the rebuilds that pass the visible tests, do not overfit the function, and were compared to the end or
  found to diverge. A comparison that was cut (too many hangs, a crash of the original) before finding anything is
  `inconclusive` and leaves `S`: agreeing until then is not the same as agreeing. Dropping only those can lower
  tightness, never raise it.
- **Left out of the index**, without a tightness but with their other numbers: functions whose body the agents could
  read (Q16), nondeterministic ones, those whose generator is too weak (ADR-001: "the report says so instead of claiming
  tightness"), and those with an empty `S`. The gaps of a nondeterministic function are not listed in `report.md`.
- **Calibration is not required.** Without it, or with one made with another budget, functions count, and every
  rendering says that nothing shows the harness would notice a difference. A function with no mutants counts, with a
  note.
- **`rebuild_rate`** is one number per run, not per function: an agent rebuilds the whole crate.
- **The crate's index** weighs each tightness by `body_nodes`: the statements, expressions, patterns and types in the
  original's body, plus the tokens of macro arguments, which have no syntax tree. Its private helpers are not included,
  as the spec says "body". It has no interval: functions share the same rebuilds, so they are not independent samples,
  and treating them as such would make the interval too narrow.
- **Order.** Functions by divergence rate (Q2); gaps by class, then by number of inputs. `report.md` shows 20 gaps in
  full, the terminal 10 functions, and `report.json` everything. Proposed tests join the gaps (T5.1).
- **Numbers read back exactly**: `serde_json` runs with `float_roundtrip`. Without it, a rate written as `0.2` was read
  as `0.19999999999999998`, and the same could happen to a float in `input_json`.
- **`--fail-under`** belongs to `molde run` (§10) and comes with it.

### Choices made in T4.4 where the spec was silent — §11

- **`expected.json`** holds, per function, how many of the rebuilds that count agree with the original, the rebuilds that
  overfit it, and its gaps by class, shape and divergent rebuilds. Inputs are left out: the smallest one found can change
  with a proptest release, and which rebuilds differ cannot. Every gap found must be expected, except in `stats`, whose
  floats split the rebuilds in more ways than the planted ones (`more_gaps`).
- The expectations hold with every test visible (`hidden_ratio = 0`), so they do not depend on the split.

### Choices made in T5.1 where the spec was silent — §5.6

- **`molde propose`** reads `gaps.json` and writes `proposals/proposals.json` (every gap, its test and the verdict) and
  `proposals/molde_gaps.rs` (the accepted tests, ready to copy). It prints the verdicts and the accepted tests.
  `--apply` and the patch are T5.3, and `[propose] generalize` does nothing until T5.2. Running `diff` or `classify`
  again discards the proposals. Copying the file over an earlier `tests/molde_gaps.rs` loses its tests, and the names
  start again at `g00`: `--apply` (T5.3) must add to it instead.
- **The tests are integration tests** of the public function, with the original's names. For the rebuilds of an
  obfuscated crate, the same tests are written with the obfuscated names.
- **What is asserted.** `assert_eq!` on the value, `assert!` for a `bool`, `#[should_panic]` for a panic, without its
  message. A result with a NaN equals nothing, so its `Debug` text is compared, unless it also has a user type or a
  hashed collection. A gap has no test, and says why, when the original hangs or crashes on its input, when a value can
  only be built inside the crate, or when the test does not compile, such as for a type without `PartialEq`.
- **`==` is the judge.** molde tells `-0.0` from `0.0`, and `assert_eq!` does not, so a gap with only that difference
  has no test. The kill-check finds this by itself.
- **The kill-check** runs in the offline execution sandbox, first on the original and then on every successful rebuild.
  A test must fail on one of its gap's rebuilds; the others it fails on are listed too. A test whose process dies fails.
  One that does not end is a kill only if that rebuild also hung on the input in `molde diff`: otherwise a slow machine
  would accept tests. One that gives no result on a rebuild does not kill it.
- **Overfit rebuilds** take part in the check and can appear among the kills, but are never the gap's own.

### License — §16

`LICENSE` in the repository is Apache-2.0, and the crates declare `license = "Apache-2.0"`. Changing to AGPL-3.0 later
is still possible while there are no external contributors; decide before accepting the first outside PR.
