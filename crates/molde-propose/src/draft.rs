//! A regression test for each gap (SPEC.md §5.6.1), before the kill-check.

use std::ops::Range;

use molde_classify::{Gap, GapKind, GapsReport};
use molde_diff::{EvaluationRecord, Observation};
use molde_extract::{ExtractReport, FnSignature, Ty, UserType};

use crate::value::{Names, Value, from_saved, from_text, is_hashed, type_code};

/// The longest line of code written on one line.
const MAX_LINE: usize = 100;
/// The longest behavior quoted in a comment, in characters.
const MAX_SHOWN: usize = 60;

/// The test for a gap, or why there is none.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub gap: String,
    pub kind: GapKind,
    pub function: String,
    /// The name of the test.
    pub name: String,
    /// The rebuilds that differ from the original on the gap's input.
    pub divergent: Vec<String>,
    /// Those of them that hang on it.
    pub hang: Vec<String>,
    pub test: Result<Test, String>,
}

/// A test that a function does what the original did. Its code depends on the crate's names.
#[derive(Debug, Clone, PartialEq)]
pub struct Test {
    name: String,
    comment: String,
    /// The function's public path, from `crate`.
    path: String,
    args: Vec<Value>,
    expected: Expected,
}

#[derive(Debug, Clone, PartialEq)]
enum Expected {
    Value(Value, Ty),
    /// The `Debug` text of the result, for one that `==` cannot compare: it holds a NaN.
    Debug(String),
    Panic,
}

impl Test {
    /// The test, for a crate with these names.
    pub fn code(&self, names: &Names<'_>) -> String {
        let args: Vec<String> = self.args.iter().map(|a| a.code(names)).collect();
        let call = format!("{}({})", names.path(&self.path), args.join(", "));
        let mut attribute = "";
        let body = match &self.expected {
            Expected::Panic => {
                attribute = "#[should_panic]\n";
                format!("let _ = {call};")
            }
            Expected::Debug(text) => assert_eq(&format!("format!(\"{{:?}}\", {call})"), text),
            Expected::Value(Value::Code(code), _) if code == "()" => format!("{call};"),
            Expected::Value(Value::Code(code), _) if code == "true" => format!("assert!({call});"),
            Expected::Value(Value::Code(code), _) if code == "false" => {
                format!("assert!(!{call});")
            }
            // A `String` compares with a `str`.
            Expected::Value(Value::String(literal), _) => assert_eq(&call, literal),
            Expected::Value(value, ty) if value.any(&Value::is_empty_collection) => format!(
                "let expected: {} = {};\n    {}",
                type_code(ty, names),
                value.code(names),
                assert_eq(&call, "expected")
            ),
            Expected::Value(value, _) => assert_eq(&call, &value.code(names)),
        };
        format!(
            "{}#[test]\n{attribute}fn {}() {{\n    {body}\n}}\n",
            self.comment, self.name
        )
    }
}

fn assert_eq(left: &str, right: &str) -> String {
    let line = format!("assert_eq!({left}, {right});");
    if line.len() + 4 <= MAX_LINE {
        line
    } else {
        format!("assert_eq!(\n        {left},\n        {right}\n    );")
    }
}

/// A test for each gap, in the order of `gaps`. `evaluations` has the gaps' inputs in their
/// saved form.
pub fn drafts(
    gaps: &GapsReport,
    evaluations: &[EvaluationRecord],
    extract: &ExtractReport,
) -> Vec<Draft> {
    let mut out = Vec::new();
    for function in &gaps.functions {
        let target = extract.targets.iter().find(|t| t.path == function.function);
        for gap in &function.gaps {
            let name = test_name(&function.function, &gap.id);
            let test = target
                .and_then(|t| Some((t.public_path.as_ref()?, t.signature.as_ref()?)))
                .ok_or_else(|| "extract.json has no signature for the function".to_owned())
                .and_then(|(path, signature)| {
                    let saved = evaluations
                        .iter()
                        .find(|e| e.function == function.function && e.input == gap.input)
                        .ok_or("evaluations.jsonl does not have the gap's input")?;
                    let (args, expected) = parts(gap, &saved.replay, signature, &extract.types)?;
                    Ok(Test {
                        name: name.clone(),
                        comment: comment(gap, function.rebuilds.len()),
                        path: path.clone(),
                        args,
                        expected,
                    })
                });
            out.push(Draft {
                gap: gap.id.clone(),
                kind: gap.kind,
                function: function.function.clone(),
                name,
                divergent: gap.divergent().into_iter().map(str::to_owned).collect(),
                hang: gap
                    .behaviors
                    .iter()
                    .filter(|b| b.did == Observation::Timeout)
                    .flat_map(|b| b.rebuilds.clone())
                    .collect(),
                test,
            });
        }
    }
    out
}

/// The arguments of the call and what it must do.
fn parts(
    gap: &Gap,
    saved: &str,
    signature: &FnSignature,
    types: &[UserType],
) -> Result<(Vec<Value>, Expected), String> {
    let inputs: Vec<&Ty> = signature.inputs.iter().map(|p| &p.ty).collect();
    let args = from_saved(saved, &inputs, types)
        .ok_or("its input has a value that only the crate itself can build")?;
    let expected = match &gap.original {
        Observation::Panic(_) => Expected::Panic,
        Observation::Timeout => return Err("the original hangs on its input".to_owned()),
        Observation::Crash(_) => {
            return Err("the original kills its process on its input".to_owned());
        }
        Observation::Value(text) => {
            let value = from_text(text, &signature.output, types)
                .ok_or("the original's result has a value that only the crate itself can build")?;
            if !value.any(&|v| matches!(v, Value::Nan(_))) {
                Expected::Value(value, signature.output.clone())
            } else if value.any(&|v| match v {
                // Its `Debug` text may be anything, or have another order each time.
                Value::User { .. } => true,
                Value::Collection(path, _) => is_hashed(path),
                _ => false,
            }) {
                return Err("the original's result has a NaN, which equals nothing".to_owned());
            } else {
                Expected::Debug(format!("{text:?}"))
            }
        }
    };
    Ok((args, expected))
}

/// `stats_median_g00` for the gap `g00` of `crate::stats::median`.
fn test_name(function: &str, gap: &str) -> String {
    let mut parts: Vec<String> = function
        .split("::")
        .skip(1)
        .map(|s| s.trim_start_matches("r#").to_lowercase())
        .collect();
    parts.push(gap.to_owned());
    parts.join("_")
}

/// What the reader must know before keeping the test.
fn comment(gap: &Gap, rebuilds: usize) -> String {
    let divergent = gap.divergent().len();
    let does = |most: bool| {
        gap.behaviors
            .iter()
            .find(|b| !b.as_original)
            .filter(|_| most)
            .map_or_else(
                || "does something else".to_owned(),
                |b| cut(&b.did.to_string()),
            )
    };
    match gap.kind {
        GapKind::Surprise => {
            let agree = gap
                .behaviors
                .iter()
                .find(|b| !b.as_original)
                .map_or(0, |b| b.rebuilds.len());
            format!(
                "// molde: surprise — confirm this is intended behavior, otherwise it may be a \
                 bug.\n// In {agree} of {rebuilds} independent implementations that pass the \
                 other tests, it {}.\n",
                does(true)
            )
        }
        GapKind::Ambiguity | GapKind::Isolated => format!(
            "// molde: {} — the other tests leave this open.\n// In {divergent} of {rebuilds} \
             independent implementations that pass them, it {}.\n",
            gap.kind,
            does(gap.kind == GapKind::Isolated)
        ),
    }
}

/// `text` on one line, and not a long one.
fn cut(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.chars().count() <= MAX_SHOWN {
        text
    } else {
        text.chars().take(MAX_SHOWN - 1).chain(['…']).collect()
    }
}

/// The text of a test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFile {
    pub text: String,
    /// The lines of each test, from 1.
    pub lines: Vec<Range<usize>>,
}

/// A file with these tests.
pub fn test_file(tests: &[String]) -> TestFile {
    let mut text = "// Regression tests proposed by molde. Each passes on the original code, and \
                    fails on at least\n// one independent implementation that passes the other \
                    tests.\n"
        .to_owned();
    let mut lines = Vec::new();
    for test in tests {
        text.push('\n');
        let start = text.lines().count() + 1;
        text.push_str(test);
        lines.push(start..text.lines().count() + 1);
    }
    TestFile { text, lines }
}

#[cfg(test)]
mod tests {
    use molde_classify::Behavior;
    use serde_json::json;

    use super::*;

    const NAMES: Names<'_> = Names {
        lib: "demo",
        renames: None,
    };

    fn value(text: &str) -> Observation {
        Observation::Value(text.to_owned())
    }

    fn gap(kind: GapKind, original: Observation, did: Observation) -> Gap {
        Gap {
            id: "g00".into(),
            kind,
            shape: Vec::new(),
            input: "(x,)".into(),
            input_json: json!([]),
            original,
            behaviors: vec![Behavior {
                rebuilds: vec!["r00".into(), "r01".into()],
                did,
                as_original: false,
            }],
            inputs: vec!["(x,)".into()],
        }
    }

    /// The draft for `gap` in a function `crate::m::f` from `input` to `output`.
    fn draft(gap: Gap, input: serde_json::Value, saved: &str, output: serde_json::Value) -> Draft {
        let extract: ExtractReport = serde_json::from_value(json!({
            "schema_version": 1, "changes": [], "tests": [], "unconverted_doctests": [],
            "renames": null,
            "targets": [{
                "path": "crate::m::f", "public_path": "crate::f", "self_ty": null,
                "file": "src/lib.rs", "line": 1, "column": 1, "skipped": [],
                "signature": {"inputs": [{"name": "x", "ty": input}], "output": output}
            }]
        }))
        .unwrap();
        let gaps: GapsReport = serde_json::from_value(json!({
            "schema_version": 1,
            "functions": [{
                "function": "crate::m::f", "rebuilds": ["r00", "r01", "r02"], "overfit": [],
                "consensus_k": 3, "gaps": [gap],
                "set_aside": {"overfit_only": 0, "not_reproduced": 0, "not_evaluated": 0}
            }]
        }))
        .unwrap();
        let evaluation: EvaluationRecord = serde_json::from_value(json!({
            "function": "crate::m::f", "input": "(x,)", "input_json": [], "replay": saved,
            "shrunk": true, "found_by": ["r00"], "outcomes": []
        }))
        .unwrap();
        drafts(&gaps, &[evaluation], &extract).remove(0)
    }

    fn code(draft: &Draft) -> String {
        let code = draft.test.as_ref().unwrap().code(&NAMES);
        syn::parse_file(&code).unwrap();
        code
    }

    fn prim(name: &str) -> serde_json::Value {
        json!({"kind": "prim", "name": name})
    }

    #[test]
    fn a_surprise_asks_to_be_confirmed() {
        let gap = gap(GapKind::Surprise, value("false"), value("true"));
        let draft = draft(gap, prim("u32"), "400", prim("bool"));
        assert_eq!(draft.divergent, ["r00", "r01"]);
        assert_eq!(
            code(&draft),
            "// molde: surprise — confirm this is intended behavior, otherwise it may be a bug.\n\
             // In 2 of 3 independent implementations that pass the other tests, it returns true.\n\
             #[test]\nfn m_f_g00() {\n    assert!(!demo::f(400));\n}\n"
        );
    }

    #[test]
    fn what_the_original_does_decides_the_assertion() {
        let ambiguous = |original| gap(GapKind::Ambiguity, original, value("9"));
        let float = json!({"kind": "option", "of": prim("f64")});
        let one = 1f64.to_bits().to_string();
        let test = |original, output| code(&draft(ambiguous(original), prim("f64"), &one, output));
        assert!(
            test(value("Some(0.5)"), float.clone())
                .contains("    assert_eq!(demo::f(1.0), Some(0.5));\n")
        );
        assert!(
            test(value("Some(NaN)"), float)
                .contains("    assert_eq!(format!(\"{:?}\", demo::f(1.0)), \"Some(NaN)\");\n")
        );
        let panics = test(Observation::Panic(None), prim("u8"));
        assert!(
            panics.contains("#[test]\n#[should_panic]\nfn m_f_g00() {\n    let _ = demo::f(1.0);")
        );
        assert!(
            panics.contains("the other tests leave this open"),
            "{panics}"
        );
        assert!(
            test(value("\"a\""), json!({"kind": "string"}))
                .contains("assert_eq!(demo::f(1.0), \"a\");")
        );
        // The type of an empty collection cannot be inferred from a comparison.
        assert!(
            test(value("[]"), json!({"kind": "vec", "of": prim("u8")})).contains(
                "    let expected: Vec<u8> = vec![];\n    assert_eq!(demo::f(1.0), expected);"
            )
        );
    }

    #[test]
    fn some_gaps_have_no_test() {
        let none = |original| {
            draft(
                gap(GapKind::Isolated, original, value("1")),
                prim("u8"),
                "1",
                prim("u8"),
            )
            .test
            .unwrap_err()
        };
        assert!(none(Observation::Timeout).contains("hangs"));
        assert!(none(Observation::Crash(String::new())).contains("kills its process"));
    }

    #[test]
    fn a_draft_knows_which_rebuilds_hang() {
        let hangs = |did| {
            let gap = gap(GapKind::Ambiguity, value("1"), did);
            draft(gap, prim("u8"), "1", prim("u8")).hang
        };
        assert_eq!(hangs(Observation::Timeout), ["r00", "r01"]);
        assert!(hangs(value("2")).is_empty());
    }

    #[test]
    fn the_file_knows_where_each_test_is() {
        let file = test_file(&["#[test]\nfn a() {}\n".into(), "#[test]\nfn b() {}\n".into()]);
        let line = |n: usize| file.text.lines().nth(n - 1).unwrap();
        assert_eq!(file.lines.len(), 2);
        assert_eq!(line(file.lines[0].start + 1), "fn a() {}");
        assert_eq!(line(file.lines[1].start + 1), "fn b() {}");
        assert_eq!(file.lines[1].end, file.text.lines().count() + 1);
    }
}
