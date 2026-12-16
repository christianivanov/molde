//! `ApiAgent`: molde's own agent loop against the Anthropic Messages API (SPEC.md §5.3,
//! ADR-003).
//!
//! The loop runs in molde, which holds the credential; the rebuild sandbox never sees it and has
//! no network. The model acts only through molde's tools (see `tools`): it lists and reads the
//! crate's files, writes `.rs` files under `src/` and runs `cargo build`, `check` or `test`, and
//! molde runs each call in the sandbox. The loop ends when the model stops, or at the first limit
//! it reaches: turns, tokens, wall-clock time or cost.
//!
//! **The cost limit is a hard stop.** Before each request molde bounds what it can cost: the
//! prompt priced as if all of it were written to the cache (the dearest way to send it), plus
//! `max_tokens` of output. `max_tokens` is cut to what the remaining budget pays for, and when
//! that is too little to be useful no request is sent. The prompt's size is estimated from the
//! previous response's usage plus two bytes per token for what was added since, which
//! overestimates for code and prose.
//!
//! Each rebuild starts from an empty conversation, so rebuilds share no context. Current models
//! take no `temperature` or seed, so the per-rebuild seed is not used.

mod client;
mod price;
mod tools;

use std::path::Path;
use std::time::Instant;

use molde_core::run::{RebuildStatus, TokenUsage};
use molde_sandbox::Sandbox;
use serde_json::{Value, json};

pub use client::{ANTHROPIC_API_URL, API_VERSION, ApiCredential};
pub use price::{PRICES_AS_OF, Price, Usage};

use client::{ApiError, Client};
use tools::Toolbox;

use crate::claude_code::agent_time;
use crate::guard::restore;
use crate::{AgentBackend, AgentError, RebuildOutcome, RebuildTask, io, verify};

/// The most output one response may have. Requests are not streamed, and longer responses risk
/// HTTP timeouts.
const MAX_OUTPUT: u64 = 16_000;
/// Below this much affordable output, molde does not send a request.
const MIN_OUTPUT: u64 = 1_024;
/// Bytes per token assumed when estimating the size of new input.
const BYTES_PER_TOKEN: u64 = 2;
/// The effort setting for models that take one: agentic coding does better above the
/// defaults of some models.
const EFFORT: &str = "high";

const SYSTEM: &str = "You are working on a Rust crate through tools. Paths are relative to the \
crate root. You can read any file of the crate, write only .rs files under src/, and run cargo \
build, check or test. There is no shell and no network.";

/// Runs molde's own agent loop against the Anthropic API.
#[derive(Debug)]
pub struct ApiAgent {
    client: Client,
    name: String,
    model: String,
    price: Price,
    effort: Option<String>,
    credential: ApiCredential,
}

impl ApiAgent {
    /// An agent for `model`, which must be one whose price molde knows (or give one with
    /// [`ApiAgent::with_price`]).
    pub fn new(credential: ApiCredential, model: &str) -> Result<Self, AgentError> {
        let known = price::model(model).ok_or_else(|| AgentError::UnknownPrice(model.into()))?;
        Ok(Self::build(
            ANTHROPIC_API_URL.into(),
            credential,
            model,
            known.price,
            known.effort.then(|| EFFORT.to_owned()),
        ))
    }

    /// With the credential in molde's environment (`ANTHROPIC_API_KEY` or
    /// `ANTHROPIC_AUTH_TOKEN`), and `ANTHROPIC_BASE_URL` if it is set.
    pub fn from_env(model: &str) -> Result<Self, AgentError> {
        let credential = ApiCredential::from_env().ok_or(AgentError::NoApiCredential)?;
        let agent = Self::new(credential, model)?;
        Ok(match std::env::var("ANTHROPIC_BASE_URL") {
            Ok(url) if !url.trim().is_empty() => agent.with_base_url(&url),
            _ => agent,
        })
    }

    /// For a model molde has no price for. `effort` is sent only if given.
    pub fn with_price(
        credential: ApiCredential,
        model: &str,
        price: Price,
        effort: Option<&str>,
    ) -> Self {
        Self::build(
            ANTHROPIC_API_URL.into(),
            credential,
            model,
            price,
            effort.map(str::to_owned),
        )
    }

    pub fn with_base_url(self, base: &str) -> Self {
        Self::build(
            base.into(),
            self.credential,
            &self.model,
            self.price,
            self.effort,
        )
    }

    fn build(
        base: String,
        credential: ApiCredential,
        model: &str,
        price: Price,
        effort: Option<String>,
    ) -> Self {
        Self {
            client: Client::new(&base, credential.clone()),
            name: format!("api:anthropic:{model}"),
            model: model.into(),
            price,
            effort,
            credential,
        }
    }

    /// The request for the conversation so far, without `max_tokens`.
    fn request(&self, messages: &[Value]) -> Value {
        let mut body = json!({
            "model": self.model,
            "system": SYSTEM,
            "tools": tools::definitions(),
            "messages": messages,
            // Caches the conversation up to its last message, so each turn pays full price only
            // for what it adds.
            "cache_control": {"type": "ephemeral"},
        });
        if let Some(effort) = &self.effort {
            body["output_config"] = json!({ "effort": effort });
        }
        body
    }

    /// The `max_tokens` the budget allows for the next request, or `None` if it allows too
    /// little. `prompt` is the estimated size of its prompt in tokens.
    fn affordable(&self, spent: &Spent, prompt: u64, task: &RebuildTask) -> Option<u64> {
        let left = task.budget.max_cost_usd - spent.cost;
        let for_output = left - self.price.prompt_ceiling(prompt);
        let mut output = (for_output / self.price.output_token(prompt)).floor();
        if !output.is_finite() || output < 0.0 {
            output = 0.0;
        }
        let mut max = MAX_OUTPUT.min(output as u64);
        if let Some(limit) = task.budget.max_tokens {
            let used = spent.tokens.input + spent.tokens.output + prompt;
            max = max.min(limit.saturating_sub(used));
        }
        (max >= MIN_OUTPUT).then_some(max)
    }
}

impl AgentBackend for ApiAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn rebuild(
        &self,
        task: &RebuildTask,
        sandbox: &mut Sandbox,
    ) -> Result<RebuildOutcome, AgentError> {
        let found = tempfile::tempdir().map_err(|e| io(Path::new("tempdir"), e))?;
        sandbox.export(found.path())?;
        let deadline = Instant::now() + agent_time(sandbox.remaining(), task.test_timeout);

        let (spent, stop) = {
            let mut toolbox = Toolbox {
                sandbox,
                deadline,
                test_timeout: task.test_timeout,
            };
            self.converse(task, &mut toolbox)?
        };

        let restored = restore(sandbox, found.path())?;
        let verification = verify(sandbox, task.test_timeout)?;
        let status = if verification.status.is_success() {
            verification.status
        } else {
            match stop {
                Stop::OutOfTime => RebuildStatus::Timeout,
                Stop::Budget(_) => RebuildStatus::BudgetExhausted,
                _ => verification.status,
            }
        };

        let mut summary = vec![spent.describe(&self.name, &stop)];
        if !restored.is_empty() {
            summary.push(restored.summary());
        }
        summary.push(verification.summary);
        Ok(RebuildOutcome {
            status,
            turns: spent.turns,
            tokens: Some(spent.tokens),
            cost_usd: Some(spent.cost),
            summary: summary.join("\n").trim().to_owned(),
        })
    }
}

/// Why the loop ended.
#[derive(Debug, Clone, PartialEq)]
enum Stop {
    /// The model stopped by itself (`end_turn`, `stop_sequence`).
    Done(String),
    /// A limit was reached: turns, tokens or cost.
    Budget(&'static str),
    OutOfTime,
    /// The model declined (`refusal`).
    Refused,
    /// The API failed after the first turn.
    Failed(String),
}

/// What the loop used so far.
#[derive(Debug, Clone, Default, PartialEq)]
struct Spent {
    turns: u32,
    tokens: TokenUsage,
    cost: f64,
    tool_calls: u32,
    tool_errors: u32,
    /// The size of the last prompt plus the last response, in tokens.
    context: u64,
    /// The model the API says answered, if it differs from the one asked for.
    served_by: Option<String>,
}

impl Spent {
    fn add(&mut self, usage: &Usage, price: &Price) {
        self.turns += 1;
        self.tokens.input += usage.prompt();
        self.tokens.output += usage.output_tokens;
        self.cost += price.cost(usage);
        self.context = usage.prompt() + usage.output_tokens;
    }

    fn describe(&self, name: &str, stop: &Stop) -> String {
        let mut line = format!("{name}: {} turns, ${:.4}", self.turns, self.cost);
        if let Some(model) = &self.served_by {
            line.push_str(&format!(" (answered by {model})"));
        }
        line.push_str(&match stop {
            Stop::Done(reason) => format!(", {reason}"),
            Stop::Budget(what) => format!(", stopped: {what} budget reached"),
            Stop::OutOfTime => ", stopped: out of time".into(),
            Stop::Refused => ", stopped: the model declined".into(),
            Stop::Failed(why) => format!(", stopped: {why}"),
        });
        line.push_str(&format!("; {} tool calls", self.tool_calls));
        if self.tool_errors > 0 {
            line.push_str(&format!(" ({} answered with an error)", self.tool_errors));
        }
        line
    }
}

impl ApiAgent {
    /// The conversation with the model, until it stops or a limit is reached.
    fn converse(
        &self,
        task: &RebuildTask,
        toolbox: &mut Toolbox<'_>,
    ) -> Result<(Spent, Stop), AgentError> {
        let files = toolbox.list()?;
        let opening = format!(
            "{}\n\nThe files of the crate:\n{}",
            task.instructions.trim_end(),
            files.text
        );
        let mut messages = vec![json!({"role": "user", "content": opening})];
        let mut spent = Spent::default();
        // Bytes added to the conversation since the last response.
        let mut added: u64 = 0;

        let stop = loop {
            if spent.turns >= task.budget.max_turns {
                break Stop::Budget("turn");
            }
            if Instant::now() >= toolbox.deadline {
                break Stop::OutOfTime;
            }
            let mut body = self.request(&messages);
            let prompt = if spent.turns == 0 {
                body.to_string().len() as u64 / BYTES_PER_TOKEN
            } else {
                spent.context + added / BYTES_PER_TOKEN
            };
            let Some(max_tokens) = self.affordable(&spent, prompt, task) else {
                break Stop::Budget(if self.cost_bound(&spent, prompt, task) {
                    "cost"
                } else {
                    "token"
                });
            };
            body["max_tokens"] = max_tokens.into();

            let response = match self.client.send(&body, toolbox.deadline) {
                Ok(response) => response,
                Err(ApiError::OutOfTime) => break Stop::OutOfTime,
                Err(error @ ApiError::Auth { .. }) => {
                    return Err(AgentError::Agent(format!("{}: {error}", self.name)));
                }
                Err(error) if spent.turns == 0 => {
                    return Err(AgentError::Agent(format!("{}: {error}", self.name)));
                }
                Err(error) => break Stop::Failed(error.to_string()),
            };
            spent.add(&response.usage, &self.price);
            if !response.model.is_empty() && response.model != self.model {
                spent.served_by = Some(response.model.clone());
            }
            let calls = tool_uses(&response.content);
            messages.push(json!({"role": "assistant", "content": response.content}));
            added = 0;

            if spent.cost >= task.budget.max_cost_usd {
                break Stop::Budget("cost");
            }
            let reason = response.stop_reason.unwrap_or_default();
            let mut reply = Vec::new();
            match reason.as_str() {
                "tool_use" => {
                    for (id, name, input) in &calls {
                        let answer = toolbox.call(name, input)?;
                        spent.tool_calls += 1;
                        spent.tool_errors += u32::from(answer.is_error);
                        reply.push(tool_result(id, &answer.text, answer.is_error));
                    }
                }
                "max_tokens" => {
                    // A tool call cut short is not run; every call still needs an answer.
                    for (id, _, _) in &calls {
                        reply.push(tool_result(id, "not run: the response was cut off", true));
                    }
                    reply.push(json!({
                        "type": "text",
                        "text": "Your response reached the output limit. Continue, in smaller steps.",
                    }));
                }
                // The API paused a long turn: sending the conversation back resumes it.
                "pause_turn" => {}
                "refusal" => break Stop::Refused,
                _ => {
                    break Stop::Done(if reason.is_empty() {
                        "stopped".into()
                    } else {
                        reason
                    });
                }
            }
            if !reply.is_empty() {
                let message = json!({"role": "user", "content": reply});
                added = message.to_string().len() as u64;
                messages.push(message);
            }
        };
        Ok((spent, stop))
    }

    /// Whether the cost limit, rather than the token limit, is what stops the next request.
    fn cost_bound(&self, spent: &Spent, prompt: u64, task: &RebuildTask) -> bool {
        let unlimited = RebuildTask {
            budget: crate::Budget {
                max_tokens: None,
                ..task.budget
            },
            ..task.clone()
        };
        self.affordable(spent, prompt, &unlimited).is_none()
    }
}

/// The `tool_use` blocks of a response: id, name and input.
fn tool_uses(content: &Value) -> Vec<(String, String, Value)> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .map(|b| {
            let text = |k: &str| {
                b.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            (
                text("id"),
                text("name"),
                b.get("input").cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
}

fn tool_result(id: &str, text: &str, is_error: bool) -> Value {
    let mut block = json!({"type": "tool_result", "tool_use_id": id, "content": text});
    if is_error {
        block["is_error"] = true.into();
    }
    block
}

#[cfg(test)]
mod tests;
