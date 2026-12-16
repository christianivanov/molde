//! The tools `ApiAgent` gives the model, and how molde runs them in the rebuild sandbox.
//!
//! The model can list and read the crate's files, write and edit `.rs` files under `src/`, and
//! run `cargo build`, `cargo check` or `cargo test`. Nothing else: no shell, no other paths.
//! A call that breaks these rules gets an error back, and the model can carry on.

use std::path::{Component, Path};
use std::time::{Duration, Instant};

use molde_sandbox::{ExecOutput, ExecStatus, Sandbox};
use serde_json::{Value, json};

use crate::AgentError;

/// The largest file the model may read or write.
const FILE_LIMIT: usize = 256 * 1024;
/// How much of `cargo`'s stdout and of its stderr the model gets back, each.
const OUTPUT_LIMIT: usize = 8 * 1024;
/// The longest a file listing may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// Cargo arguments the model may not pass: another toolchain, configuration or manifest, or
/// unstable flags.
const FORBIDDEN_ARGS: [&str; 5] = ["+", "--config", "-Z", "--manifest-path", "--target-dir"];
const MAX_ARGS: usize = 16;

/// The tool definitions sent with every request.
pub(crate) fn definitions() -> Value {
    let tool = |name: &str, description: &str, properties: Value| {
        let required: Vec<&String> = properties
            .as_object()
            .map(|p| p.keys().collect())
            .unwrap_or_default();
        json!({
            "name": name,
            "description": description,
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
        })
    };
    let path =
        json!({"type": "string", "description": "Relative to the crate root, e.g. src/lib.rs."});
    json!([
        tool(
            "list_files",
            "List every file of the crate, with paths relative to the crate root.",
            json!({}),
        ),
        tool(
            "read_file",
            "Read a file of the crate.",
            json!({"path": path}),
        ),
        tool(
            "write_file",
            "Create or replace a .rs file under src/ with the given content.",
            json!({"path": path, "content": {"type": "string"}}),
        ),
        tool(
            "edit_file",
            "Replace one occurrence of old_text with new_text in a .rs file under src/. \
             old_text must occur exactly once in the file.",
            json!({"path": path, "old_text": {"type": "string"}, "new_text": {"type": "string"}}),
        ),
        tool(
            "cargo",
            "Run `cargo build`, `cargo check` or `cargo test` in the crate, offline, with the \
             given extra arguments (for example a test name filter), and get its exit status \
             and output.",
            json!({
                "subcommand": {"type": "string", "enum": ["build", "check", "test"]},
                "args": {"type": "array", "items": {"type": "string"}},
            }),
        ),
    ])
}

/// What a tool call gave back: its text, and whether it is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    pub text: String,
    pub is_error: bool,
}

impl Answer {
    fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

/// Where tools run, and until when.
pub(crate) struct Toolbox<'a> {
    pub sandbox: &'a mut Sandbox,
    pub deadline: Instant,
    pub test_timeout: Duration,
}

impl Toolbox<'_> {
    /// Runs one call. An `Err` means the sandbox failed, not the call.
    pub fn call(&mut self, name: &str, input: &Value) -> Result<Answer, AgentError> {
        let text = |key: &str| input.get(key).and_then(Value::as_str);
        Ok(match name {
            "list_files" => self.list()?,
            "read_file" => match text("path") {
                Some(path) => self.read(path),
                None => Answer::error("read_file needs a path"),
            },
            "write_file" => match (text("path"), text("content")) {
                (Some(path), Some(content)) => self.write(path, content),
                _ => Answer::error("write_file needs a path and a content"),
            },
            "edit_file" => match (text("path"), text("old_text"), text("new_text")) {
                (Some(path), Some(old), Some(new)) => self.edit(path, old, new),
                _ => Answer::error("edit_file needs a path, an old_text and a new_text"),
            },
            "cargo" => {
                let args: Option<Vec<&str>> = match input.get("args") {
                    None | Some(Value::Null) => Some(Vec::new()),
                    Some(Value::Array(items)) => items.iter().map(Value::as_str).collect(),
                    Some(_) => None,
                };
                match (text("subcommand"), args) {
                    (Some(sub), Some(args)) => self.cargo(sub, &args)?,
                    _ => Answer::error("cargo needs a subcommand and a list of string args"),
                }
            }
            other => Answer::error(format!("there is no tool named {other}")),
        })
    }

    /// Every file of the crate, one per line.
    pub fn list(&mut self) -> Result<Answer, AgentError> {
        let argv = [
            "find",
            ".",
            "-type",
            "f",
            "-not",
            "-path",
            "./target/*",
            "-not",
            "-path",
            "./.git/*",
        ];
        let out = self.sandbox.exec(&argv, None, LIST_TIMEOUT)?;
        if !out.success() {
            return Ok(Answer::error(format!(
                "cannot list the files: {}",
                out.stderr.text().trim()
            )));
        }
        let mut files: Vec<String> = out
            .stdout
            .text()
            .lines()
            .map(|l| l.trim_start_matches("./").to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        files.sort();
        Ok(Answer::ok(files.join("\n")))
    }

    fn read(&self, path: &str) -> Answer {
        if let Err(why) = readable(path) {
            return Answer::error(why);
        }
        match self.sandbox.read_file(path, FILE_LIMIT as u64) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Answer::ok(text),
                Err(_) => Answer::error(format!("{path} is not UTF-8 text")),
            },
            Err(error) => Answer::error(format!("cannot read {path}: {error}")),
        }
    }

    fn write(&self, path: &str, content: &str) -> Answer {
        if let Err(why) = writable(path) {
            return Answer::error(why);
        }
        if content.len() > FILE_LIMIT {
            return Answer::error(format!("files are limited to {FILE_LIMIT} bytes"));
        }
        match self.sandbox.write_file(path, content.as_bytes()) {
            Ok(()) => Answer::ok(format!("wrote {path} ({} bytes)", content.len())),
            Err(error) => Answer::error(format!("cannot write {path}: {error}")),
        }
    }

    fn edit(&self, path: &str, old: &str, new: &str) -> Answer {
        if let Err(why) = writable(path) {
            return Answer::error(why);
        }
        let current = self.read(path);
        if current.is_error {
            return current;
        }
        let found = current.text.matches(old).count();
        if old.is_empty() || found != 1 {
            return Answer::error(format!(
                "old_text must occur exactly once in {path}; it occurs {found} times"
            ));
        }
        let edited = current.text.replacen(old, new, 1);
        let wrote = self.write(path, &edited);
        if wrote.is_error {
            wrote
        } else {
            Answer::ok(format!("edited {path}"))
        }
    }

    fn cargo(&mut self, subcommand: &str, args: &[&str]) -> Result<Answer, AgentError> {
        if !["build", "check", "test"].contains(&subcommand) {
            return Ok(Answer::error("the subcommand must be build, check or test"));
        }
        if args.len() > MAX_ARGS {
            return Ok(Answer::error(format!("at most {MAX_ARGS} arguments")));
        }
        if let Some(arg) = args
            .iter()
            .find(|a| FORBIDDEN_ARGS.iter().any(|f| a.starts_with(f)))
        {
            return Ok(Answer::error(format!("the argument {arg} is not allowed")));
        }
        let timeout = self
            .test_timeout
            .min(self.deadline.saturating_duration_since(Instant::now()));
        if timeout.is_zero() {
            return Ok(Answer::error("out of time"));
        }
        let mut argv = vec!["cargo", subcommand];
        argv.extend_from_slice(args);
        let out = self.sandbox.exec(&argv, None, timeout)?;
        Ok(Answer::ok(describe(&out)))
    }
}

/// A path inside the crate, written plainly: relative, with no `..` and not into `target/`.
fn readable(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    let plain = !path.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return Err(format!(
            "{path}: use a path relative to the crate root, without `..`"
        ));
    }
    if p.starts_with("target") {
        return Err(format!("{path}: build output cannot be read"));
    }
    Ok(())
}

/// A `.rs` file under `src/`: the only files the agent may change.
fn writable(path: &str) -> Result<(), String> {
    readable(path)?;
    let p = Path::new(path);
    if !p.starts_with("src") || p.extension().is_none_or(|e| e != "rs") {
        return Err(format!(
            "{path}: only .rs files under src/ may be written; tests, Cargo.toml and other files \
             must stay as they are"
        ));
    }
    Ok(())
}

/// `cargo`'s exit status and output, cut to a size the model can take.
fn describe(out: &ExecOutput) -> String {
    let status = match out.status {
        ExecStatus::Exited(code) => format!("exit status: {code}"),
        ExecStatus::TimedOut => "timed out".into(),
        ExecStatus::Expired => "out of time: the rebuild's wall-clock budget ran out".into(),
    };
    format!(
        "{status}\n--- stderr ---\n{}\n--- stdout ---\n{}",
        clip(out.stderr.text().trim()),
        clip(out.stdout.text().trim())
    )
}

/// `text` if it is short enough, or its start and its end: the first compiler errors and the
/// test summary both matter.
fn clip(text: &str) -> String {
    if text.len() <= OUTPUT_LIMIT {
        return text.to_owned();
    }
    let head = floor(text, OUTPUT_LIMIT / 3);
    let tail = ceil(text, text.len() - (OUTPUT_LIMIT - head));
    format!(
        "{}\n[... {} bytes left out ...]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

fn floor(text: &str, mut i: usize) -> usize {
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil(text: &str, mut i: usize) -> usize {
    while !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_source_files_can_be_written() {
        assert!(writable("src/lib.rs").is_ok());
        assert!(writable("src/a/b.rs").is_ok());
        for bad in [
            "tests/it.rs",
            "Cargo.toml",
            "src/data.txt",
            "build.rs",
            "src/../tests/it.rs",
            "/src/lib.rs",
            "./src/lib.rs",
            "",
        ] {
            assert!(writable(bad).is_err(), "{bad}");
        }
        assert!(readable("tests/it.rs").is_ok());
        assert!(readable("../original/src/lib.rs").is_err());
        assert!(readable("target/debug/x").is_err());
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let text = format!("first error\n{}\ntest result: FAILED", "é".repeat(20_000));
        let clipped = clip(&text);
        assert!(clipped.len() <= OUTPUT_LIMIT + 64);
        assert!(clipped.starts_with("first error"));
        assert!(clipped.ends_with("test result: FAILED"));
        assert!(clipped.contains("bytes left out"));
        assert_eq!(clip("short"), "short");
    }

    #[test]
    fn every_tool_has_a_strict_schema() {
        let tools = definitions();
        let tools = tools.as_array().unwrap();
        assert_eq!(tools.len(), 5);
        for tool in tools {
            assert_eq!(tool["strict"], true);
            let schema = &tool["input_schema"];
            assert_eq!(schema["additionalProperties"], false);
            let properties = schema["properties"].as_object().unwrap();
            assert_eq!(
                schema["required"].as_array().unwrap().len(),
                properties.len()
            );
        }
    }
}
