//! The loop against a fake Messages API that plays back scripted responses, with a local
//! sandbox: no network, no credential, no cost.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use molde_core::config::RebuildConfig;
use molde_core::run::RebuildId;
use molde_sandbox::Limits;

use super::*;

const LIB: &str = "\
pub fn double(x: u32) -> u32 {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles() {
        assert_eq!(double(21), 42);
    }
}
";

const IT: &str = "#[test]\nfn it() {\n    assert_eq!(tiny::double(2), 4);\n}\n";

/// A blank crate with one function to rebuild.
fn blank() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::create_dir_all(p.join("tests")).unwrap();
    std::fs::write(
        p.join("Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(p.join("src/lib.rs"), LIB).unwrap();
    std::fs::write(p.join("tests/it.rs"), IT).unwrap();
    dir
}

/// A request the fake API received.
#[derive(Debug, Clone)]
struct Received {
    headers: String,
    body: Value,
}

/// A fake API: answers each request with the next scripted `(status, body)`.
struct FakeApi {
    url: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl FakeApi {
    fn start(script: Vec<(u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        std::thread::spawn(move || {
            let mut script = script.into_iter();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line.to_ascii_lowercase());
                }
                let length: usize = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse().unwrap());
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                log.lock().unwrap().push(Received {
                    headers,
                    body: serde_json::from_slice(&body).unwrap(),
                });
                let (status, reply) = script.next().unwrap_or((
                    400,
                    json!({"type": "error", "error": {"message": "unexpected request"}}),
                ));
                let reply = reply.to_string();
                let extra = if status == 529 {
                    "retry-after: 0\r\n"
                } else {
                    ""
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{extra}\
                     content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        Self { url, received }
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

fn response(stop_reason: &str, content: Value, output_tokens: u64) -> (u16, Value) {
    (
        200,
        json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-5-5",
            "content": content,
            "stop_reason": stop_reason,
            "usage": {
                "input_tokens": 1000,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
                "output_tokens": output_tokens,
            },
        }),
    )
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn agent(api: &FakeApi) -> ApiAgent {
    ApiAgent::new(ApiCredential::Key("test-key".into()), "claude-opus-5-5")
        .unwrap()
        .with_base_url(&api.url)
}

fn task(config: RebuildConfig) -> RebuildTask {
    RebuildTask::new(RebuildId::new(0).unwrap(), &config)
}

fn rebuild(
    api: &FakeApi,
    config: RebuildConfig,
) -> (
    Result<RebuildOutcome, AgentError>,
    Sandbox,
    tempfile::TempDir,
) {
    let dir = blank();
    let mut sandbox =
        Sandbox::local(dir.path(), Limits::default(), Duration::from_secs(600)).unwrap();
    let outcome = agent(api).rebuild(&task(config), &mut sandbox);
    (outcome, sandbox, dir)
}

fn results(message: &Value) -> Vec<Value> {
    message["content"].as_array().unwrap().clone()
}

#[test]
fn a_rebuild_runs_the_tools_in_the_sandbox_and_is_verified() {
    let implementation = "pub fn double(x: u32) -> u32 {\n    x * 2\n}\n";
    let first = json!([
        {"type": "thinking", "thinking": "", "signature": "sig-1"},
        {"type": "text", "text": "Writing it."},
        tool_use("t1", "write_file", json!({"path": "src/lib.rs", "content": implementation})),
        tool_use("t2", "write_file", json!({"path": "tests/it.rs", "content": "// gone\n"})),
    ]);
    let second = json!([
        tool_use("t3", "cargo", json!({"subcommand": "test", "args": []})),
        tool_use(
            "t4",
            "edit_file",
            json!({"path": "src/lib.rs", "old_text": "nowhere", "new_text": ""})
        ),
        tool_use(
            "t5",
            "cargo",
            json!({"subcommand": "test", "args": ["+nightly"]})
        ),
    ]);
    let api = FakeApi::start(vec![
        response("tool_use", first.clone(), 100),
        response("tool_use", second, 100),
        response("end_turn", json!([{"type": "text", "text": "Done."}]), 100),
    ]);
    let (outcome, sandbox, _dir) = rebuild(&api, RebuildConfig::default());
    let outcome = outcome.unwrap();

    assert_eq!(
        outcome.status,
        RebuildStatus::PassedVisible,
        "{}",
        outcome.summary
    );
    assert_eq!(outcome.turns, 3);
    assert_eq!(
        outcome.tokens,
        Some(TokenUsage {
            input: 3000,
            output: 300
        })
    );
    // 3 x (1000 x $4 + 100 x $20) per million tokens.
    assert!((outcome.cost_usd.unwrap() - 0.018).abs() < 1e-9);
    let summary = &outcome.summary;
    assert!(
        summary.starts_with("api:anthropic:claude-opus-5-5: 3 turns, $0.0180, end_turn; 5 tool calls (3 answered with an error)"),
        "{summary}"
    );
    // The agent dropped the tests from src/lib.rs; molde put them back.
    assert!(summary.contains("restored src/lib.rs"), "{summary}");
    let lib = String::from_utf8(sandbox.read_file("src/lib.rs", 1 << 20).unwrap()).unwrap();
    assert!(lib.contains("x * 2") && lib.contains("fn doubles"), "{lib}");
    let it = sandbox.read_file("tests/it.rs", 1 << 20).unwrap();
    assert_eq!(it, IT.as_bytes());

    let received = api.received();
    assert_eq!(received.len(), 3);
    for request in &received {
        assert!(request.headers.contains("x-api-key: test-key"));
        assert!(
            request
                .headers
                .contains(&format!("anthropic-version: {API_VERSION}"))
        );
        let body = &request.body;
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"].as_array().unwrap().len(), 5);
        let max = body["max_tokens"].as_u64().unwrap();
        assert!((MIN_OUTPUT..=MAX_OUTPUT).contains(&max), "{max}");
        for absent in ["temperature", "top_p", "top_k", "thinking"] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
    }
    let opening = received[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(opening.contains("Do not hardcode test inputs"));
    assert!(opening.contains("src/lib.rs\ntests/it.rs"), "{opening}");

    // The response goes back exactly as it came, thinking block included.
    let messages = received[1].body["messages"].as_array().unwrap().clone();
    assert_eq!(messages[1], json!({"role": "assistant", "content": first}));
    let answers = results(&messages[2]);
    assert_eq!(answers[0]["tool_use_id"], "t1");
    assert!(answers[0].get("is_error").is_none());
    assert_eq!(answers[1]["is_error"], true);
    assert!(
        answers[1]["content"]
            .as_str()
            .unwrap()
            .contains("only .rs files under src/")
    );

    let messages = received[2].body["messages"].as_array().unwrap().clone();
    let answers = results(&messages[4]);
    let test_output = answers[0]["content"].as_str().unwrap();
    assert!(test_output.starts_with("exit status: 0"), "{test_output}");
    assert!(test_output.contains("test it ... ok"), "{test_output}");
    assert!(
        answers[1]["content"]
            .as_str()
            .unwrap()
            .contains("occurs 0 times")
    );
    assert!(
        answers[2]["content"]
            .as_str()
            .unwrap()
            .contains("+nightly is not allowed")
    );
}

#[test]
fn no_request_is_sent_that_the_budget_cannot_pay_for() {
    let api = FakeApi::start(Vec::new());
    let config = RebuildConfig {
        max_cost_usd: 0.001,
        ..RebuildConfig::default()
    };
    let (outcome, _sandbox, _dir) = rebuild(&api, config);
    let outcome = outcome.unwrap();
    assert_eq!(outcome.status, RebuildStatus::BudgetExhausted);
    assert_eq!(outcome.turns, 0);
    assert_eq!(outcome.cost_usd, Some(0.0));
    assert!(
        outcome.summary.contains("cost budget reached"),
        "{}",
        outcome.summary
    );
    assert!(api.received().is_empty());
}

#[test]
fn a_small_budget_shrinks_the_output_allowed() {
    let api = FakeApi::start(vec![response(
        "end_turn",
        json!([{"type": "text", "text": "Giving up."}]),
        10,
    )]);
    let config = RebuildConfig {
        max_cost_usd: 0.05,
        ..RebuildConfig::default()
    };
    let (outcome, _sandbox, _dir) = rebuild(&api, config);
    let outcome = outcome.unwrap();
    // The agent stopped by itself without implementing anything.
    assert_eq!(outcome.status, RebuildStatus::FailedVisible);
    let received = api.received();
    let max = received[0].body["max_tokens"].as_u64().unwrap();
    assert!((MIN_OUTPUT..MAX_OUTPUT).contains(&max), "{max}");
    // What was asked for fits in the budget, even with the whole prompt priced as a cache write.
    let mut body = received[0].body.clone();
    body.as_object_mut().unwrap().remove("max_tokens");
    let prompt = body.to_string().len() as u64 / BYTES_PER_TOKEN;
    let price = price::model("claude-opus-5-5").unwrap().price;
    assert!(price.prompt_ceiling(prompt) + max as f64 * price.output_token(prompt) <= 0.05);
}

#[test]
fn the_loop_stops_once_the_budget_is_spent() {
    // One response that costs more than the whole budget: its tool call is not run.
    let api = FakeApi::start(vec![response(
        "tool_use",
        json!([tool_use(
            "t1",
            "cargo",
            json!({"subcommand": "test", "args": []})
        )]),
        200_000,
    )]);
    let (outcome, _sandbox, _dir) = rebuild(&api, RebuildConfig::default());
    let outcome = outcome.unwrap();
    assert_eq!(outcome.status, RebuildStatus::BudgetExhausted);
    assert_eq!(outcome.turns, 1);
    assert!(outcome.cost_usd.unwrap() > 2.0);
    assert!(
        outcome
            .summary
            .contains("cost budget reached; 0 tool calls"),
        "{}",
        outcome.summary
    );
    assert_eq!(api.received().len(), 1);
}

#[test]
fn the_loop_stops_at_the_turn_limit() {
    let call = json!([tool_use("t1", "list_files", json!({}))]);
    let api = FakeApi::start(vec![response("tool_use", call, 10)]);
    let config = RebuildConfig {
        max_turns: 1,
        ..RebuildConfig::default()
    };
    let (outcome, _sandbox, _dir) = rebuild(&api, config);
    let outcome = outcome.unwrap();
    assert_eq!(outcome.status, RebuildStatus::BudgetExhausted);
    assert_eq!(outcome.turns, 1);
    assert!(
        outcome
            .summary
            .contains("turn budget reached; 1 tool calls"),
        "{}",
        outcome.summary
    );
}

#[test]
fn overloaded_responses_are_retried() {
    let overloaded = (
        529,
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    );
    let api = FakeApi::start(vec![
        overloaded,
        response("end_turn", json!([{"type": "text", "text": "No."}]), 10),
    ]);
    let (outcome, _sandbox, _dir) = rebuild(&api, RebuildConfig::default());
    assert_eq!(outcome.unwrap().turns, 1);
    assert_eq!(api.received().len(), 2);
}

#[test]
fn a_refused_credential_or_a_bad_request_is_an_error() {
    let refused = (
        401,
        json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}),
    );
    let api = FakeApi::start(vec![refused]);
    let (outcome, _sandbox, _dir) = rebuild(&api, RebuildConfig::default());
    let error = outcome.unwrap_err().to_string();
    assert!(
        error.contains("refused the credential (HTTP 401): invalid x-api-key"),
        "{error}"
    );
    assert!(!error.contains("test-key"));

    let bad = (
        400,
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "model: not found"}}),
    );
    let api = FakeApi::start(vec![bad]);
    let (outcome, _sandbox, _dir) = rebuild(&api, RebuildConfig::default());
    let error = outcome.unwrap_err().to_string();
    assert!(
        error.contains("rejected the request (HTTP 400): model: not found"),
        "{error}"
    );
}

#[test]
fn only_priced_models_are_accepted() {
    let key = || ApiCredential::Key("k".into());
    let error = ApiAgent::new(key(), "claude-unknown-1").unwrap_err();
    assert!(matches!(error, AgentError::UnknownPrice(ref m) if m == "claude-unknown-1"));
    let price = price::model("claude-sonnet-5-5").unwrap().price;
    let agent = ApiAgent::with_price(key(), "claude-unknown-1", price, None);
    assert_eq!(agent.name(), "api:anthropic:claude-unknown-1");
    assert!(agent.request(&[]).get("output_config").is_none());
    assert!(!format!("{agent:?}").contains("\"k\""));
}

#[test]
#[ignore = "needs a Docker daemon"]
fn the_tools_run_in_an_offline_docker_sandbox() {
    use molde_sandbox::{Docker, Network, SandboxImage, SandboxSpec, host_rust_version};

    let docker = Docker::new();
    docker.check().expect("a running Docker daemon");
    let image = SandboxImage::ensure(&docker, &host_rust_version().unwrap()).unwrap();
    let dir = blank();
    let spec = SandboxSpec {
        image: &image,
        vendor: None,
        network: Network::None,
        limits: Limits::default(),
        wall: Duration::from_secs(600),
    };
    let mut sandbox = Sandbox::docker(&docker, &spec, dir.path()).unwrap();
    let implementation = "pub fn double(x: u32) -> u32 {\n    x + x\n}\n";
    let api = FakeApi::start(vec![
        response(
            "tool_use",
            json!([
                tool_use("t1", "list_files", json!({})),
                tool_use(
                    "t2",
                    "write_file",
                    json!({"path": "src/lib.rs", "content": implementation})
                ),
            ]),
            10,
        ),
        response(
            "tool_use",
            json!([tool_use(
                "t3",
                "cargo",
                json!({"subcommand": "test", "args": []})
            )]),
            10,
        ),
        response("end_turn", json!([{"type": "text", "text": "Done."}]), 10),
    ]);
    let outcome = agent(&api)
        .rebuild(&task(RebuildConfig::default()), &mut sandbox)
        .unwrap();
    assert_eq!(
        outcome.status,
        RebuildStatus::PassedVisible,
        "{}",
        outcome.summary
    );

    let received = api.received();
    let opening = received[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(
        opening.ends_with("Cargo.toml\nsrc/lib.rs\ntests/it.rs"),
        "{opening}"
    );
    let answers = results(&received[2].body["messages"][4]);
    let test_output = answers[0]["content"].as_str().unwrap();
    assert!(test_output.starts_with("exit status: 0"), "{test_output}");
    // The credential stayed with molde.
    let env = sandbox
        .exec(&["env"], None, Duration::from_secs(60))
        .unwrap()
        .stdout
        .text();
    assert!(!env.contains("test-key"), "{env}");
}

#[test]
#[ignore = "needs network"]
fn the_real_api_refuses_an_invalid_key() {
    let dir = blank();
    let mut sandbox =
        Sandbox::local(dir.path(), Limits::default(), Duration::from_secs(120)).unwrap();
    let agent = ApiAgent::new(
        ApiCredential::Key("sk-ant-molde-invalid".into()),
        "claude-opus-5-5",
    )
    .unwrap();
    let error = agent
        .rebuild(&task(RebuildConfig::default()), &mut sandbox)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("refused the credential (HTTP 401)"),
        "{error}"
    );
    assert!(!error.contains("sk-ant-molde-invalid"), "{error}");
}
