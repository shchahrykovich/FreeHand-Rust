//! The agent loop end to end against a fake model server on 127.0.0.1: no real API is called. Each test scripts the
//! server's replies (Responses, Messages or Chat Completions streams) and checks what the agent sent and wrote.

use freehand::runtime::agent::{Agent, TurnError, NO_RESULT};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const KEY_ENV: &str = "FH_TEST_KEY";
const KEY: &str = "test-key-not-a-secret";

/// One FREEHAND_HOME for the whole test binary (the variable is process-wide), and the fake key.
fn setup() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        std::env::set_var("FREEHAND_HOME", &dir);
        std::env::set_var(KEY_ENV, KEY);
        dir
    })
}

#[derive(Debug, Clone)]
struct Req {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

enum Reply {
    Sse(String),
    Status(u16, String),
}

struct Fake {
    base: String,
    requests: Arc<Mutex<Vec<Req>>>,
}

/// Serve the scripted replies, one per request, in order.
fn serve(replies: Vec<Reply>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut headers = vec![];
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            let len: usize = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.parse().unwrap())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push(Req { path, headers, body });
            let out = match replies.next() {
                Some(Reply::Sse(text)) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: \
                    close\r\n\r\n{text}"
                ),
                Some(Reply::Status(code, text)) => format!(
                    "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
                        close\r\n\r\n{text}",
                    text.len()
                ),
                None => "HTTP/1.1 500 Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_string(),
            };
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    Fake { base, requests }
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn usage() -> Value {
    json!({"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 200}, "output_tokens": 50,
           "output_tokens_details": {"reasoning_tokens": 10}})
}

fn responses_call(call_id: &str, command: &str) -> Reply {
    let args = json!({"command": command, "description": "Run a test command"}).to_string();
    Reply::Sse(sse(&[
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "function_call", "id": "fc_1", "call_id": call_id, "name": "bash", "arguments": args}}),
        json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.1-sol",
            "usage": usage()}}),
    ]))
}

fn responses_text(text: &str) -> Reply {
    Reply::Sse(sse(&[
        json!({"type": "response.output_text.delta", "delta": text}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text",
                   "text": text}]}}),
        json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.1-sol",
            "usage": usage()}}),
    ]))
}

/// A session directory with the given config (api_base, key variable and workdir filled in).
fn session(fake: &Fake, mut config: Value, task: &str) -> (tempfile::TempDir, PathBuf) {
    setup();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("session");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let base =
        config.get("api_base").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or(format!("{}/v1", fake.base));
    config["api_base"] = json!(base);
    config["api_key_env"] = json!(KEY_ENV);
    config["workdir"] = json!(work.to_string_lossy());
    config["reasoning_effort"] = json!("low");
    std::fs::write(root.join("config.json"), config.to_string()).unwrap();
    std::fs::write(root.join("prompt.md"), "You are a test agent.\n").unwrap();
    std::fs::write(root.join("task.md"), task).unwrap();
    (tmp, root)
}

fn agent(root: &Path) -> Agent {
    let mut a = Agent::new(root).unwrap();
    a.log_to_stderr = false;
    a
}

fn transcript(root: &Path) -> Vec<Value> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(root.join("transcript.json")).unwrap()).unwrap();
    v["items"].as_array().unwrap().clone()
}

fn journal_kinds(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("log/journal.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["kind"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn responses_turn_runs_bash_and_writes_the_session_files() {
    let fake = serve(vec![responses_call("call_1", "echo hi"), responses_text("All done.")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "say hi");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);

    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].path, "/v1/responses");
    assert_eq!(reqs[0].header("authorization"), Some(&*format!("Bearer {KEY}")));
    assert_eq!(reqs[0].body["model"], "gpt-6.1-sol");
    assert_eq!(reqs[0].body["instructions"], "You are a test agent.\n");
    assert_eq!(reqs[0].body["input"][0]["content"][0]["text"], "say hi");
    assert_eq!(reqs[0].body["tools"][0]["name"], "bash");
    let second = reqs[1].body["input"].as_array().unwrap();
    let output = second.iter().find(|i| i["type"] == "function_call_output").unwrap();
    assert_eq!(output["call_id"], "call_1");
    assert!(output["output"].as_str().unwrap().starts_with("hi\n[exit 0, "));

    let items = transcript(&root);
    let raw = std::fs::read_to_string(root.join("transcript.json")).unwrap();
    assert!(raw.starts_with("{\n \"items\": [\n  {") && raw.ends_with("]\n}\n"), "Python json.dumps(indent=1) layout");
    let status = items.iter().find(|i| i["role"] == "developer").unwrap();
    assert!(status["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("[harness] turn 1 | context 1,000 tokens | total in 1,000 (cached 200) out 50"));
    let reply = items.iter().rev().find(|i| i["role"] == "assistant").unwrap();
    assert_eq!(reply["content"][0]["text"], "All done.");
    // the status line follows every turn, the last one included, as in the Python runtime
    assert!(items.last().unwrap()["content"][0]["text"].as_str().unwrap().starts_with("[harness] turn 2 |"));

    let meta: Value = serde_json::from_str(&std::fs::read_to_string(root.join(".state/meta.json")).unwrap()).unwrap();
    assert_eq!(meta["status"], "done");
    assert_eq!(meta["finish_summary"], "All done.");
    assert_eq!(meta["model_calls"], 2);
    assert_eq!(meta["bash_calls"], 1);
    assert_eq!(meta["turn"], 2);
    assert!(root.join("log/outputs/t001_c1.txt").is_file());
    assert!(root.join(".state/transcript.last_good.json").is_file());
    assert_eq!(std::fs::read_to_string(root.join("log/result.md")).unwrap(), "# done\n\nAll done.\n");
    let kinds = journal_kinds(&root);
    for k in ["model_call", "tool_call", "tool_result", "assistant", "finish"] {
        assert!(kinds.contains(&k.to_string()), "journal has {k}: {kinds:?}");
    }
}

#[test]
fn a_server_error_is_retried() {
    let fake = serve(vec![Reply::Status(500, r#"{"error": {"message": "boom"}}"#.into()), responses_text("ok")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    assert_eq!(fake.requests.lock().unwrap().len(), 2);
    assert_eq!(a.meta["throttle_waits"], 1);
    assert_eq!(a.meta["finish_summary"], "ok");
}

#[test]
fn a_rejected_key_ends_the_run_with_a_readable_error() {
    let fake = serve(vec![Reply::Status(
        401,
        r#"{"error": {"message": "Incorrect API key", "code": "invalid_api_key"}}"#.into(),
    )]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 1);
    assert_eq!(fake.requests.lock().unwrap().len(), 1, "a non-retryable code is not retried");
    let summary = a.meta["finish_summary"].as_str().unwrap();
    assert!(summary.starts_with("127.0.0.1 did not accept the API key (HTTP 401): Incorrect API key."), "{summary}");
}

#[test]
fn an_edited_transcript_is_adopted_before_the_next_call() {
    let fake = serve(vec![responses_text("first"), responses_text("second")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol", "max_turns": null}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("hello", vec![], true).unwrap().0, "replied");
    // the person (or the model, through bash) rewrites the transcript between turns
    let edited =
        json!({"items": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "edited"}]}]});
    std::fs::write(root.join("transcript.json"), edited.to_string()).unwrap();
    assert_eq!(a.submit("again", vec![], true).unwrap(), ("replied".to_string(), "second".to_string()));
    let reqs = fake.requests.lock().unwrap().clone();
    let input = reqs[1].body["input"].as_array().unwrap();
    assert_eq!(input[0]["content"][0]["text"], "edited");
    let notes: Vec<&str> =
        input.iter().filter(|i| i["role"] == "developer").map(|i| i["content"][0]["text"].as_str().unwrap()).collect();
    // user, reply and status line before the edit; the edited file has one item
    assert!(notes.iter().any(|n| n.contains("loaded your edited transcript.json (3 -> 1 items)")), "{notes:?}");
    assert!(journal_kinds(&root).contains(&"transcript_edit".to_string()));
    assert_eq!(a.meta["transcript_edits"], 1);
}

#[test]
fn a_resumed_session_gives_unanswered_calls_a_result() {
    let fake = serve(vec![]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    std::fs::create_dir_all(root.join(".state")).unwrap();
    std::fs::write(root.join(".state/meta.json"), json!({"turn": 3, "session_id": "abc"}).to_string()).unwrap();
    let items = json!({"items": [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
        {"type": "function_call", "call_id": "c9", "name": "bash", "arguments": "{\"command\": \"sleep 100\"}"}]});
    std::fs::write(root.join("transcript.json"), items.to_string()).unwrap();
    let mut a = agent(&root);
    assert!(a.start().unwrap(), "resumed");
    let items = transcript(&root);
    assert_eq!(items[2], json!({"type": "function_call_output", "call_id": "c9", "output": NO_RESULT}));
    assert!(a.notes[0].contains("1 tool call(s) had no result"));
}

#[test]
fn cancelling_kills_the_running_command() {
    let fake = serve(vec![responses_call("call_1", "sleep 30")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let mut a = agent(&root);
    let shared = a.shared.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        shared.cancel();
    });
    let t0 = Instant::now();
    assert!(matches!(a.run(), Err(TurnError::Cancelled)));
    assert!(t0.elapsed() < Duration::from_secs(10), "the sleep was killed");
    a.interrupted();
    let items = transcript(&root);
    let last = items.iter().rev().find(|i| i["type"] == "function_call_output").unwrap();
    assert_eq!(last["output"], "[interrupted by the user before this finished]");
}

#[test]
fn anthropic_messages_stream_with_a_tool_call() {
    let tool = sse(&[
        json!({"type": "message_start", "message": {"id": "m1", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5",
               "content": [], "stop_reason": null, "usage": {"input_tokens": 100, "output_tokens": 1,
                   "cache_read_input_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "",
            "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "**Plan** \
            list"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1",
            "name": "bash", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta",
            "partial_json": "{\"command\": \"echo "}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta",
            "partial_json": "claude\", \"description\": \"Say\"}"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {"output_tokens": 30}}),
        json!({"type": "message_stop"}),
    ]);
    let text = sse(&[
        json!({"type": "message_start", "message": {"id": "m2", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5",
               "content": [], "usage": {"input_tokens": 50, "output_tokens": 1, "cache_read_input_tokens": 100}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Printed it."}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
        json!({"type": "message_stop"}),
    ]);
    let fake = serve(vec![Reply::Sse(tool), Reply::Sse(text)]);
    let (_tmp, root) =
        session(&fake, json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].path, "/v1/messages");
    assert_eq!(reqs[0].header("x-api-key"), Some(KEY));
    assert_eq!(reqs[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(reqs[0].body["stream"], true);
    assert_eq!(reqs[0].body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(reqs[0].body["tools"][0]["input_schema"]["required"], json!(["command", "description"]));
    let items = transcript(&root);
    assert_eq!(items[1]["content"][0], json!({"type": "thinking", "thinking": "**Plan** list", "signature": "sig"}));
    assert_eq!(items[1]["content"][1]["input"], json!({"command": "echo claude", "description": "Say"}));
    let result = &items[2]["content"][0];
    assert_eq!(result["tool_use_id"], "toolu_1");
    assert!(result["content"].as_str().unwrap().starts_with("claude\n[exit 0"));
    // the second request sends the first reply back with its thinking block and a cache breakpoint
    assert_eq!(reqs[1].body["messages"][1]["content"][0]["signature"], "sig");
    assert_eq!(a.meta["input_tokens"], 250);
    assert_eq!(a.meta["cached_tokens"], 100);
    assert_eq!(a.meta["finish_summary"], "Printed it.");
}

#[test]
fn chat_completions_stream_with_a_tool_call() {
    let chunk = |delta: Value, finish: Value| {
        json!({"model": "m", "choices": [{"index": 0, "delta": delta,
        "finish_reason": finish}]})
    };
    let tool = sse(&[
        chunk(json!({"role": "assistant", "reasoning_content": "think"}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "bash",
                "arguments": "{\"command\""}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": ": \"echo chat\", \"description\": \
                \"x\"}"}}]}),
            json!("tool_calls"),
        ),
        json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 3}}),
    ]) + "data: [DONE]\n\n";
    let text = sse(&[chunk(json!({"content": "fine"}), json!("stop"))]) + "data: [DONE]\n\n";
    let fake = serve(vec![Reply::Sse(tool), Reply::Sse(text)]);
    let (_tmp, root) = session(&fake, json!({"model": "deepseek-v4-pro", "provider": "openai-chat"}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].path, "/v1/chat/completions");
    assert_eq!(reqs[0].body["messages"][0], json!({"role": "system", "content": "You are a test agent.\n"}));
    assert_eq!(reqs[0].body["stream_options"], json!({"include_usage": true}));
    let items = transcript(&root);
    assert_eq!(
        items[1]["tool_calls"][0]["function"]["arguments"],
        "{\"command\": \"echo chat\", \"description\": \"x\"}"
    );
    assert_eq!(items[1]["reasoning_content"], "think");
    assert_eq!(items[2]["role"], "tool");
    assert!(items[2]["content"].as_str().unwrap().starts_with("chat\n[exit 0"));
    assert_eq!(a.meta["finish_summary"], "fine");
}

#[test]
fn the_command_line_prints_json_events_and_the_result() {
    let fake = serve(vec![responses_call("call_1", "echo from-cli"), responses_text("CLI done.")]);
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args([
            "-p",
            "run it",
            "--json",
            "--api-base",
            &format!("{}/v1", fake.base),
            "--api-key-env",
            KEY_ENV,
            "--effort",
            "low",
        ])
        .current_dir(work.path())
        .env("FREEHAND_HOME", home.path())
        .env(KEY_ENV, KEY)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let events: Vec<Value> =
        String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(events[0]["type"], "session");
    assert_eq!(events[0]["schema"], 1);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"tool_start") && types.contains(&"tool_end") && types.contains(&"text"), "{types:?}");
    let result = events.last().unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["status"], "done");
    assert_eq!(result["summary"], "CLI done.");
    // the task carried the context block, and the session is listed for this directory
    let reqs = fake.requests.lock().unwrap().clone();
    let first = reqs[0].body["input"][0]["content"][0]["text"].as_str().unwrap();
    assert!(first.starts_with("<context>\n<environment>\ncwd: ") && first.ends_with("</context>\n\nrun it\n"));
    let listed = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args(["sessions", "--all"])
        .env("FREEHAND_HOME", home.path())
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("run it"));
}

#[test]
fn the_command_line_refuses_to_start_without_credentials() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args(["-p", "task", "--api-key-env", "FH_TEST_UNSET_KEY"])
        .current_dir(work.path())
        .env("FREEHAND_HOME", home.path())
        .env_remove("FH_TEST_UNSET_KEY")
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Not signed in."));
    assert!(
        std::fs::read_dir(home.path().join("sessions")).map(|d| d.count()).unwrap_or(0) == 0,
        "the session was removed"
    );
}
