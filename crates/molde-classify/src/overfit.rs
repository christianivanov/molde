//! `overfit.json`: which rebuilds overfit which targets, and the evidence (SPEC.md §5.5, §6).

use std::collections::BTreeSet;

use molde_extract::{ExtractReport, HiddenTest};
use proc_macro2::{TokenStream, TokenTree};
use serde::{Deserialize, Serialize};

use crate::hardcode::{Hardcoding, TargetRef};
use crate::hidden::HiddenOutcome;

/// The `overfit.json` schema version.
pub const OVERFIT_SCHEMA_VERSION: u32 = 1;

/// The contents of `overfit.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverfitReport {
    pub schema_version: u32,
    /// How many tests the split hid.
    pub hidden_tests: usize,
    /// The threshold of the literal heuristic.
    pub min_hardcoded_literals: usize,
    /// One entry per successful rebuild.
    pub rebuilds: Vec<RebuildOverfit>,
}

impl OverfitReport {
    /// Whether `rebuild` overfits `function` (a target path).
    pub fn is_overfit(&self, rebuild: &str, function: &str) -> bool {
        self.rebuilds
            .iter()
            .any(|r| r.rebuild == rebuild && r.overfit.iter().any(|f| f == function))
    }
}

/// What the overfit checks found in one rebuild.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebuildOverfit {
    pub rebuild: String,
    pub hidden: HiddenCheck,
    /// Targets that compare their inputs with the visible tests' literals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardcoded: Vec<Hardcoding>,
    /// The targets this rebuild overfits, by path: it leaves their tightness index.
    pub overfit: Vec<String>,
}

impl RebuildOverfit {
    /// The verdict from the evidence: a target overfits if it hardcodes test literals, or if a
    /// hidden test that exercises it fails.
    pub fn new(rebuild: String, hidden: HiddenCheck, hardcoded: Vec<Hardcoding>) -> Self {
        let mut overfit: BTreeSet<String> = hardcoded.iter().map(|h| h.function.clone()).collect();
        if let HiddenCheck::Ran { results, .. } = &hidden {
            for result in results.iter().filter(|r| r.outcome.is_failure()) {
                overfit.extend(result.functions.iter().cloned());
            }
        }
        Self {
            rebuild,
            hidden,
            hardcoded,
            overfit: overfit.into_iter().collect(),
        }
    }

    /// The hidden tests it fails.
    pub fn failed(&self) -> Vec<&HiddenResult> {
        match &self.hidden {
            HiddenCheck::Ran { results, .. } => {
                results.iter().filter(|r| r.outcome.is_failure()).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// How the hidden tests went against a rebuild.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HiddenCheck {
    /// The split hid no test.
    NoHiddenTests,
    /// The rebuild with its hidden tests did not build: no evidence either way.
    DidNotCompile { summary: String },
    Ran {
        /// The run was cut by its timeout.
        timed_out: bool,
        results: Vec<HiddenResult>,
    },
}

/// One hidden test against one rebuild.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenResult {
    /// The test's id in `extract.json`.
    pub id: String,
    pub outcome: HiddenOutcome,
    /// The targets it exercises, by path (see [`tested_functions`]).
    pub functions: Vec<String>,
}

/// The targets of `report` as the rebuilds name them: under obfuscation, their new names.
pub fn rebuild_targets(report: &ExtractReport) -> Vec<TargetRef> {
    let map = report.renames.as_ref();
    let ident = |name: &str| map.map_or_else(|| name.to_owned(), |m| m.ident(name).to_owned());
    report
        .targets
        .iter()
        .map(|t| {
            let name = t.path.rsplit("::").next().unwrap_or(&t.path);
            // The self type as written, `geom::Point<T>`: its last name.
            let self_ty = t.self_ty.as_deref().map(|ty| {
                let bare = ty.split('<').next().unwrap_or(ty);
                ident(bare.rsplit("::").next().unwrap_or(bare).trim())
            });
            TargetRef {
                path: t.path.clone(),
                file: map.map_or_else(|| t.file.clone(), |m| m.file(&t.file)),
                name: ident(name),
                self_ty,
            }
        })
        .collect()
}

/// The targets a hidden test exercises: those whose name it mentions (with the self type, for
/// an associated function). If it mentions none, through a helper or a macro, every target.
pub fn tested_functions(test: &HiddenTest, targets: &[TargetRef]) -> Vec<String> {
    let mut idents = BTreeSet::new();
    if let Ok(tokens) = test.source.parse::<TokenStream>() {
        collect_idents(tokens, &mut idents);
    }
    let named: Vec<String> = targets
        .iter()
        .filter(|t| {
            idents.contains(&t.name) && t.self_ty.as_ref().is_none_or(|ty| idents.contains(ty))
        })
        .map(|t| t.path.clone())
        .collect();
    if named.is_empty() {
        targets.iter().map(|t| t.path.clone()).collect()
    } else {
        named
    }
}

fn collect_idents(tokens: TokenStream, out: &mut BTreeSet<String>) {
    for tree in tokens {
        match tree {
            TokenTree::Ident(i) => {
                out.insert(i.to_string());
            }
            TokenTree::Group(g) => collect_idents(g.stream(), out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use molde_extract::TestGroup;

    use super::*;
    use crate::hardcode::HardcodedLiteral;

    fn target(path: &str, name: &str, self_ty: Option<&str>) -> TargetRef {
        TargetRef {
            path: path.to_owned(),
            file: PathBuf::from("src/lib.rs"),
            name: name.to_owned(),
            self_ty: self_ty.map(str::to_owned),
        }
    }

    fn test(source: &str) -> HiddenTest {
        HiddenTest {
            id: "crate::tests::t".into(),
            group: TestGroup::Unit,
            file: PathBuf::from("src/lib.rs"),
            module: vec!["tests".into()],
            source: source.into(),
        }
    }

    #[test]
    fn hidden_tests_name_the_functions_they_exercise() {
        let targets = [
            target("crate::parse", "parse", None),
            target("crate::Point::new", "new", Some("Point")),
            target("crate::fmt", "fmt", None),
        ];
        let functions = |s: &str| tested_functions(&test(s), &targets);
        assert_eq!(
            functions("#[test] fn t() { assert_eq!(parse(\"1\"), Ok(1)); }"),
            ["crate::parse"]
        );
        assert_eq!(
            functions("#[test] fn t() { let p = Point::new(1, 2); let v = Vec::new(); }"),
            ["crate::Point::new"]
        );
        // `new` alone is not `Point::new`; then nothing is named, so every target.
        assert_eq!(functions("#[test] fn t() { Vec::<u8>::new(); }").len(), 3);
    }

    #[test]
    fn the_verdict_joins_both_kinds_of_evidence() {
        let hardcoded = vec![Hardcoding {
            function: "crate::a".into(),
            literals: vec![HardcodedLiteral {
                literal: "3".into(),
                in_fn: "a".into(),
            }],
        }];
        let result = |id: &str, outcome, functions: &[&str]| HiddenResult {
            id: id.into(),
            outcome,
            functions: functions.iter().map(|s| (*s).to_owned()).collect(),
        };
        let hidden = HiddenCheck::Ran {
            timed_out: true,
            results: vec![
                result("t1", HiddenOutcome::Passed, &["crate::b"]),
                result("t2", HiddenOutcome::TimedOut, &["crate::c"]),
                result("t3", HiddenOutcome::NotFound, &["crate::d"]),
            ],
        };
        let entry = RebuildOverfit::new("r01".into(), hidden, hardcoded);
        assert_eq!(entry.overfit, ["crate::a", "crate::c"]);
        assert_eq!(entry.failed().len(), 1);
        let report = OverfitReport {
            schema_version: OVERFIT_SCHEMA_VERSION,
            hidden_tests: 3,
            min_hardcoded_literals: 3,
            rebuilds: vec![entry],
        };
        assert!(report.is_overfit("r01", "crate::c"));
        assert!(!report.is_overfit("r01", "crate::b"));
        assert!(!report.is_overfit("r00", "crate::a"));

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["rebuilds"][0]["hidden"]["status"], "ran");
        assert_eq!(
            json["rebuilds"][0]["hidden"]["results"][1]["outcome"],
            "timed_out"
        );
        let back: OverfitReport = serde_json::from_value(json).unwrap();
        assert_eq!(back, report);
    }
}
