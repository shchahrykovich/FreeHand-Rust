//! The agent loop end to end against a fake model server on 127.0.0.1: no real API is called. Each test scripts the
//! server's replies (Responses, Messages or Chat Completions streams) and checks what the agent sent and wrote.

mod common;

use common::*;
use freehand::runtime::agent::{Agent, TurnError, NO_RESULT};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[test]
fn a_replayed_tool_call_runs_once() {
    // Upstream #570: a service that sends one output item twice made the command run twice.
    let Reply::Sse(text) = responses_call("call_1", "echo ran >> runs") else { unreachable!() };
    let (item, end) = text.split_once("\n\n").unwrap();
    let fake = serve(vec![Reply::Sse(format!("{item}\n\n{item}\n\n{end}")), responses_text("ok")]);
    let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "go");
    assert_eq!(agent(&root).run().unwrap(), 0);
    let reqs = fake.requests.lock().unwrap().clone();
    let sent = reqs[1].body["input"].as_array().unwrap();
    assert_eq!(sent.iter().filter(|i| i["type"] == "function_call_output").count(), 1);
    assert_eq!(std::fs::read_to_string(tmp.path().join("work/runs")).unwrap(), "ran\n");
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
fn terminal_stream_error_codes_are_not_retried() {
    for code in ["invalid_prompt", "insufficient_quota"] {
        let error = json!({"type": "invalid_request_error", "code": code, "message": "Invalid prompt"});
        let failure = Reply::Sse(sse(&[json!({"type": "error", "error": error})]));
        let fake = serve(vec![failure, responses_text("ok")]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
        let mut a = agent(&root);
        assert_eq!(a.run().unwrap(), 1, "{code}");
        assert_eq!(fake.requests.lock().unwrap().len(), 1, "{code} is not retried");
        assert_eq!(a.meta["throttle_waits"], 0, "{code}");
    }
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
    assert_eq!(reqs[0].body["tools"][0]["input_schema"]["required"], json!(["command"]));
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

// upstream f0e2395: deleting a session removes a link in Freehand's home, never what it points to
#[cfg(unix)]
#[test]
fn deleting_a_session_never_follows_a_link_out_of_the_home() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let keep = |name: &str| {
        let d = outside.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("keep.txt"), "keep").unwrap();
        d
    };
    let rm = |id: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
            .args(["sessions", "rm", id, "--yes"])
            .env("FREEHAND_HOME", home.path())
            .output()
            .unwrap()
    };
    let sessions = home.path().join("sessions");
    let trace = home.path().join("trace");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&trace).unwrap();

    // a session folder that is itself a link is refused (upstream 9f33bc6): its lock would be made outside
    symlink(keep("linked"), sessions.join("20260101-000000-aaaa")).unwrap();
    let out = rm("20260101-000000-aaaa");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("is a link or not a directory"), "{said}");
    assert!(sessions.join("20260101-000000-aaaa").is_symlink());
    let files: Vec<_> = std::fs::read_dir(outside.path().join("linked")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files, [outside.path().join("linked/keep.txt")]);

    // a real session folder that holds a link to a folder outside
    let real = sessions.join("20260101-000000-bbbb");
    std::fs::create_dir_all(&real).unwrap();
    symlink(keep("inner"), real.join("log")).unwrap();
    symlink(keep("linked-trace"), trace.join("20260101-000000-bbbb")).unwrap();
    let out = rm("20260101-000000-bbbb");
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!real.exists());
    assert!(!trace.join("20260101-000000-bbbb").is_symlink(), "the trace link is gone");
    assert!(outside.path().join("linked-trace/keep.txt").is_file());
    assert!(outside.path().join("inner/keep.txt").is_file());
}

/// A session in `home` that never ran, with a call trace: (session folder, trace folder).
fn idle_session(home: &Path, id: &str) -> (PathBuf, PathBuf) {
    let (d, trace) = (home.join("sessions").join(id), home.join("trace").join(id));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::create_dir_all(&trace).unwrap();
    std::fs::write(d.join("session.json"), json!({"id": id, "title": "kept"}).to_string()).unwrap();
    std::fs::write(trace.join("requests.jsonl"), "{}\n").unwrap();
    (d, trace)
}

#[test]
fn deleting_a_session_that_runs_elsewhere_is_refused() {
    // Upstream #496: the folder and the trace were removed under the running turn.
    let home = tempfile::tempdir().unwrap();
    let (d, trace) = idle_session(home.path(), "20260101-000000-cccc");
    let rm = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
            .args(["sessions", "rm", "20260101-000000-cccc", "-y"])
            .env("FREEHAND_HOME", home.path())
            .output()
            .unwrap()
    };
    let lock = freehand::util::FileLock::try_exclusive(&d.join(".state/session.lock")).unwrap().unwrap();
    let out = rm();
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("the model is working in that session in another Freehand"), "{said}");
    assert!(d.join("session.json").is_file() && trace.join("requests.jsonl").is_file());
    drop(lock);
    assert_eq!(rm().status.code(), Some(0));
    assert!(!d.exists() && !trace.exists());
}

#[test]
fn deleting_a_session_whose_checkpoint_is_still_being_saved_is_refused() {
    // Upstream #885: the Python Freehand holds this lock, shared, while it saves the files after a reply.
    use std::os::unix::io::AsRawFd;
    let home = tempfile::tempdir().unwrap();
    let (d, trace) = idle_session(home.path(), "20260101-000000-eeee");
    let rm = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
            .args(["sessions", "rm", "20260101-000000-eeee", "-y"])
            .env("FREEHAND_HOME", home.path())
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(d.join(".state")).unwrap();
    let file = std::fs::File::create(d.join(".state/checkpoint.lock")).unwrap();
    // SAFETY: flock on a file descriptor this test owns.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) }, 0);
    let out = rm();
    assert_eq!(out.status.code(), Some(1));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(said, "A file checkpoint or deletion is in progress. Try again shortly.\n");
    assert!(d.join("session.json").is_file() && trace.join("requests.jsonl").is_file());
    drop(file);
    assert_eq!(rm().status.code(), Some(0));
    assert!(!d.exists() && !trace.exists());
}

#[test]
fn deleting_a_session_without_an_answer_keeps_it() {
    let home = tempfile::tempdir().unwrap();
    let (d, trace) = idle_session(home.path(), "20260101-000000-dddd");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args(["sessions", "rm", "20260101-000000-dddd"])
        .env("FREEHAND_HOME", home.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "No answer; nothing was deleted (use -y).\n");
    assert!(d.is_dir() && trace.is_dir());
}

#[cfg(feature = "gui")]
#[test]
fn the_window_stops_before_opening_when_the_session_to_resume_is_unknown() {
    let home = setup();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args(["--resume", "no-such-session", "app"])
        .env("FREEHAND_HOME", home)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // a window that opens would wait for a person: close it, and fail
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() && start.elapsed() < std::time::Duration::from_secs(20) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("No single session matches 'no-such-session'"), "{out:?}");
}

fn bash_use(n: u32, command: &str) -> Value {
    json!({"type": "tool_use", "id": format!("toolu_bash_{n}"), "name": "bash",
        "input": {"command": command, "description": "Run"}})
}

/// The tool_use ids that an endpoint which does not join consecutive user messages finds without a tool_result in
/// the message right after their assistant message: it answers such a request with HTTP 400.
fn unpaired_calls(messages: &[Value]) -> Vec<String> {
    let ids = |m: &Value, kind: &str, key: &str| -> Vec<String> {
        m["content"]
            .as_array()
            .map(|c| c.iter().filter(|b| b["type"] == kind).map(|b| b[key].as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    };
    let mut missing = vec![];
    for (i, m) in messages.iter().enumerate() {
        if m["role"] != "assistant" {
            continue;
        }
        let after = messages.get(i + 1).filter(|n| n["role"] == "user").map(|n| ids(n, "tool_result", "tool_use_id"));
        let after = after.unwrap_or_default();
        missing.extend(ids(m, "tool_use", "id").into_iter().filter(|c| !after.contains(c)));
    }
    missing
}

fn result_ids(m: &Value) -> Vec<String> {
    m["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter(|b| b["type"] == "tool_result")
                .map(|b| b["tool_use_id"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn anthropic_parallel_tool_results_go_out_in_one_message() {
    // Upstream #298: one user message per result is fine for Anthropic, which joins them; a compatible endpoint
    // (DeepSeek) answers 400 to every later request of the session.
    let fake = serve(vec![
        anthropic_reply(&[bash_use(1, "echo one"), bash_use(2, "echo two")], "tool_use"),
        anthropic_reply(&[json!({"type": "text", "text": "both ran"})], "end_turn"),
    ]);
    let config = json!({"model": "deepseek-v4-pro", "provider": "anthropic", "api_base": fake.base,
        "status_line": false});
    let (_tmp, root) = session(&fake, config, "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    assert_eq!(a.meta["finish_summary"], "both ran");
    let reqs = fake.requests.lock().unwrap().clone();
    let sent = reqs[1].body["messages"].as_array().unwrap().clone();
    assert_eq!(unpaired_calls(&sent), Vec::<String>::new());
    let at = sent.iter().position(|m| m["role"] == "assistant").unwrap();
    assert_eq!(result_ids(&sent[at + 1]), ["toolu_bash_1", "toolu_bash_2"]);
    // The transcript keeps its shape: one message per result.
    let kept: Vec<Vec<String>> = transcript(&root).iter().map(result_ids).filter(|r| !r.is_empty()).collect();
    assert_eq!(kept, [["toolu_bash_1"], ["toolu_bash_2"]]);
}

#[test]
fn anthropic_result_added_after_a_crash_joins_the_ones_already_there() {
    // The process stopped between two parallel calls: the repaired result must not sit in a message of its own.
    let fake = serve(vec![anthropic_reply(&[json!({"type": "text", "text": "resumed"})], "end_turn")]);
    let config = json!({"model": "deepseek-v4-pro", "provider": "anthropic", "api_base": fake.base,
        "status_line": false});
    let (_tmp, root) = session(&fake, config, "t");
    let mut a = agent(&root);
    a.start().unwrap();
    a.items = vec![
        json!({"role": "user", "content": [{"type": "text", "text": "t"}]}),
        json!({"role": "assistant", "content": [bash_use(1, "a"), bash_use(2, "b")]}),
        json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_bash_1", "content": "a"}]}),
    ];
    a.save_transcript(true).unwrap();
    a.save_meta();
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    assert_eq!(a.meta["finish_summary"], "resumed");
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    let sent = reqs[0].body["messages"].as_array().unwrap().clone();
    assert_eq!(unpaired_calls(&sent), Vec::<String>::new());
    let at = sent.iter().position(|m| m["role"] == "assistant").unwrap();
    let mut ids = result_ids(&sent[at + 1]);
    ids.sort();
    assert_eq!(ids, ["toolu_bash_1", "toolu_bash_2"]);
}

/// A session whose files say it ran before: four turns, one message.
fn session_with_history(fake: &Fake) -> (tempfile::TempDir, PathBuf, String, String) {
    let (tmp, root) = session(fake, json!({"model": "gpt-6.1-sol"}), "t");
    std::fs::create_dir_all(root.join(".state")).unwrap();
    let transcript = r#"{"items": [{"role": "user", "content": "keep me"}]}"#.to_string();
    let meta = r#"{"turn": 4, "session_id": "keep-this"}"#.to_string();
    std::fs::write(root.join("transcript.json"), &transcript).unwrap();
    std::fs::write(root.join(".state/meta.json"), &meta).unwrap();
    (tmp, root, transcript, meta)
}

#[test]
fn a_second_process_leaves_a_busy_session_untouched() {
    // Upstream #287: the crash handler wrote the empty state of a process that never loaded the session.
    let fake = serve(vec![]);
    let (_tmp, root, transcript, meta) = session_with_history(&fake);
    let lock = freehand::util::FileLock::try_exclusive(&root.join(".state/session.lock")).unwrap().unwrap();
    assert_eq!(freehand::runtime::agent::run_session(&root, false), 2);
    drop(lock);
    assert_eq!(std::fs::read_to_string(root.join("transcript.json")).unwrap(), transcript);
    assert_eq!(std::fs::read_to_string(root.join(".state/meta.json")).unwrap(), meta);
    assert!(!root.join(".state/last_error.txt").exists());
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[test]
fn a_start_on_malformed_metadata_keeps_the_transcript() {
    let fake = serve(vec![]);
    let (_tmp, root, transcript, _) = session_with_history(&fake);
    std::fs::write(root.join(".state/meta.json"), "{not json").unwrap();
    assert_eq!(freehand::runtime::agent::run_session(&root, false), 1);
    assert_eq!(std::fs::read_to_string(root.join("transcript.json")).unwrap(), transcript);
    let error = std::fs::read_to_string(root.join(".state/last_error.txt")).unwrap();
    assert!(error.contains("meta.json"), "{error}");
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[test]
fn model_list_and_sign_in_requests_send_the_user_agent() {
    // Upstream #364: gateways such as Cloudflare refuse a request without a User-Agent of its own (HTTP 403, 1010).
    use freehand::runtime::http;
    let body = r#"{"data": [{"id": "m1"}]}"#.to_string();
    let fake = serve(vec![Reply::Status(200, body.clone()), Reply::Status(200, body)]);
    let wait = Duration::from_secs(10);
    assert_eq!(http::get_json(&format!("{}/v1/models", fake.base), Some("key"), wait).unwrap()["data"][0]["id"], "m1");
    http::post_form(&format!("{}/oauth/token", fake.base), &[("grant_type", "refresh_token")], wait).unwrap();
    let agent = format!("freehand/{}", freehand::runtime::agent::VERSION);
    let reqs = fake.requests.lock().unwrap().clone();
    let seen: Vec<(&str, Option<&str>)> = reqs.iter().map(|r| (r.path.as_str(), r.header("user-agent"))).collect();
    assert_eq!(seen, [("/v1/models", Some(agent.as_str())), ("/oauth/token", Some(agent.as_str()))]);
}

/// An agent whose transcript holds four long exchanges, so that there is an older part to summarize.
fn long_conversation(fake: &Fake, compaction: Value) -> (tempfile::TempDir, PathBuf, Agent) {
    let config = json!({"model": "gpt-6.1-sol", "max_turns": null, "compaction": compaction});
    let (tmp, root) = session(fake, config, "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    for i in 0..4 {
        a.items.push(json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": format!("question {i} {}", "x".repeat(4000))}]}));
        a.items.push(json!({"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": format!("answer {i} {}", "y".repeat(4000))}]}));
    }
    (tmp, root, a)
}

fn first_text(a: &Agent) -> &str {
    a.items[0]["content"][0]["text"].as_str().unwrap()
}

const SUMMARIZED: &str = "The conversation history before this point was compacted into the following summary:";

#[test]
fn with_summaries_off_a_fallback_waits_for_the_window_edge() {
    let fake = serve(vec![responses_text("checkpoint")]);
    // a start point chosen for opted-in compaction does not apply to the fallback
    let opts = json!({"enabled": false, "threshold_tokens": 1000, "reserve_tokens": 1000, "keep_recent_tokens": 1500});
    let (_tmp, root, mut a) = long_conversation(&fake, opts);
    let before = a.context_tokens();
    a.cfg.insert("context_window".into(), json!(before + 1000));
    assert!(!a.compact_context(false).unwrap());
    assert_eq!(fake.requests.lock().unwrap().len(), 0);
    a.cfg.insert("context_window".into(), json!(before + 999));
    assert!(a.compact_context(false).unwrap());
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    assert!(first_text(&a).starts_with(SUMMARIZED));
    let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
    let event: Value =
        journal.lines().map(|l| serde_json::from_str(l).unwrap()).rfind(|e: &Value| e["kind"] == "compaction").unwrap();
    assert_eq!((&event["reason"], &event["fallback"]), (&json!("fallback"), &json!(true)));
    let keys: Vec<&String> = event.as_object().unwrap().keys().rev().take(3).collect();
    assert_eq!(keys, ["fallback", "reason", "archive"], "the key order of the Python journal");
}

#[test]
fn the_fallback_needs_a_known_window_before_the_overflow() {
    let fake = serve(vec![]);
    let (_tmp, _root, mut a) = long_conversation(&fake, json!({"enabled": false, "threshold_tokens": 1000}));
    a.cfg.remove("context_window");
    assert!(!a.compact_context(false).unwrap());
    assert_eq!(fake.requests.lock().unwrap().len(), 0);
}

#[test]
fn the_fallback_summarizes_once_on_overflow_then_retries() {
    let fake = serve(vec![too_long(), responses_text("checkpoint"), responses_text("finished")]);
    let (_tmp, _root, mut a) = long_conversation(&fake, json!({"enabled": false, "keep_recent_tokens": 1500}));
    assert_eq!(a.run_turn(true).unwrap(), ("replied".to_string(), "finished".to_string()));
    assert_eq!(fake.requests.lock().unwrap().len(), 3);
    assert!(first_text(&a).starts_with(SUMMARIZED));

    // still too long after the summary: the turn ends, without a second summary
    let fake = serve(vec![too_long(), responses_text("checkpoint"), too_long()]);
    let (_tmp, _root, mut a) = long_conversation(&fake, json!({"enabled": false, "keep_recent_tokens": 1500}));
    assert_eq!(a.run_turn(true).unwrap().0, "context_full");
    assert_eq!(fake.requests.lock().unwrap().len(), 3);

    // nothing older to summarize
    let fake = serve(vec![too_long()]);
    let (_tmp, _root, mut a) = long_conversation(&fake, json!({"enabled": false}));
    a.items.truncate(1);
    assert_eq!(a.run_turn(true).unwrap().0, "context_full");
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
}

#[test]
fn a_failed_summary_says_what_was_wrong_with_it_and_keeps_the_context() {
    // Upstream #1537: one sentence named four possible reasons.
    let message = |content: Value, status: &str| {
        let item = json!({"type": "message", "id": "m", "role": "assistant", "content": [content]});
        Reply::Sse(sse(&[
            json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
            json!({"type": format!("response.{status}"), "response": {"status": status, "usage": usage(),
                "incomplete_details": {"reason": "max_output_tokens"}}}),
        ]))
    };
    for (reply, reason) in [
        (responses_empty(), "the model returned an empty summary"),
        (message(json!({"type": "output_text", "text": "half"}), "incomplete"), "stopped before finishing the summary"),
        (message(json!({"type": "refusal", "refusal": "No."}), "completed"), "the model declined to summarize"),
        (responses_call("c1", "touch ran"), "requested a tool while summarizing; no tool was run"),
    ] {
        let fake = serve(vec![reply]);
        let (_tmp, root, mut a) = long_conversation(&fake, json!({"keep_recent_tokens": 1500}));
        let before = a.items.clone();
        assert!(!a.compact_context(true).unwrap(), "{reason}");
        let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
        let events = journal.lines().map(|l| serde_json::from_str::<Value>(l).unwrap());
        let errors: Vec<Value> =
            events.filter(|e| e["kind"] == "compaction_failed").map(|e| e["error"].clone()).collect();
        assert!(errors.len() == 1 && errors[0].as_str().unwrap().contains(reason), "{reason}: {errors:?}");
        assert!(a.items == before && compaction_archives(&root).is_empty(), "{reason}");
    }
}

#[test]
fn a_failed_summary_is_retried_after_a_restart_without_another_message() {
    // Upstream #1537: the turn was over, and only a new message could start another summary.
    for succeeds in [true, false] {
        let mut replies = vec![too_long(), responses_empty()];
        replies.extend(if succeeds {
            vec![responses_text("checkpoint"), responses_text("finished")]
        } else {
            vec![responses_empty()]
        });
        let fake = serve(replies);
        let (_tmp, root, mut a) = long_conversation(&fake, json!({"enabled": false, "keep_recent_tokens": 1500}));
        a.save_transcript(true).unwrap();
        assert_eq!(a.submit("the new question", vec![], true).unwrap().0, "context_full");
        assert_eq!(fake.requests.lock().unwrap().len(), 2, "the request and its summary");
        let (before, turn) = (a.items.clone(), a.meta["turn"].as_i64().unwrap());
        assert_eq!(saved_meta(&root)["retry_compaction"], true);

        let mut reopened = agent(&root);
        reopened.start().unwrap();
        assert!(reopened.can_resume(turn) && !reopened.can_resume(turn - 1));
        let (status, _) = reopened.resume(turn).unwrap();
        let sent = fake.requests.lock().unwrap().len();
        if succeeds {
            assert_eq!((status.as_str(), sent), ("replied", 4), "the summary comes first, then the same request");
            let asked = json!(reopened.items).to_string().matches("the new question").count();
            assert!(asked == 1 && first_text(&reopened).starts_with(SUMMARIZED));
            assert_eq!(saved_meta(&root).get("retry_compaction"), None);
        } else {
            assert_eq!((status.as_str(), sent), ("context_full", 3), "the request that is too long is not sent again");
            assert!(reopened.items == before && transcript(&root) == before);
            assert!(reopened.can_resume(reopened.meta["turn"].as_i64().unwrap()));
        }
        let stale = reopened.resume(turn);
        assert!(matches!(stale, Err(TurnError::Io(m)) if m == "This failed request is no longer current."));

        let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
        let events: Vec<Value> = journal.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(events.iter().filter(|e| e["kind"] == "user").count(), 1);
        let ends: Vec<&Value> = events.iter().filter(|e| e["kind"] == "turn_end").collect();
        assert_eq!(ends.len(), if succeeds { 1 } else { 2 });
        let keys: Vec<&String> = ends[0].as_object().unwrap().keys().rev().take(3).collect();
        assert_eq!(keys, ["retry_compaction", "summary", "status"], "the key order of the Python journal");
        assert_eq!((&ends[0]["status"], &ends[0]["retry_compaction"]), (&json!("context_full"), &json!(true)));
    }
}

#[test]
fn a_full_context_with_nothing_to_summarize_offers_no_retry() {
    let fake = serve(vec![too_long()]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("one very long message", vec![], true).unwrap().0, "context_full");
    assert!(!a.can_resume(a.meta["turn"].as_i64().unwrap()));
    assert_eq!(saved_meta(&root).get("retry_compaction"), None);
    let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
    let end: Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!((&end["kind"], &end["retry_compaction"]), (&json!("turn_end"), &json!(false)));
}

#[test]
fn a_request_too_large_in_bytes_keeps_its_images_and_is_not_summarized_or_retried() {
    // Upstream #1210: HTTP 413 was taken for a full context, which cost a summary that could not help.
    for detail in ["Request Entity Too Large", "Payload too large (independent of context window)"] {
        let refused = Reply::Status(413, json!({"error": {"message": detail}}).to_string());
        let fake = serve(vec![refused, responses_text("checkpoint")]);
        let (_tmp, root, mut a) = long_conversation(&fake, json!({"enabled": false, "keep_recent_tokens": 1500}));
        let image = json!({"type": "input_image", "image_url": format!("data:image/png;base64,{PNG_B64}")});
        a.items.push(json!({"type": "message", "role": "user", "content": [image]}));
        a.save_transcript(true).unwrap();
        let before = a.items.clone();
        let (status, message) = a.run_turn(true).unwrap();
        assert_eq!((status.as_str(), fake.requests.lock().unwrap().len()), ("error", 1), "{message}");
        let said = message.contains(&format!("(HTTP 413): {detail}. Earlier images count toward the size limit."));
        assert!(said, "{message}");
        assert!(message.ends_with("Try fewer or smaller attachments, or start a new conversation."), "{message}");
        assert!(a.items == before && transcript(&root) == before);
        assert!(compaction_archives(&root).is_empty());
    }
}

#[test]
fn a_token_limit_sent_as_http_413_is_still_a_full_context() {
    let limit = json!({"error": {"message": "Copilot prompt token limit exceeded (205,000 > 200,000 tokens)."}});
    let refused = Reply::Status(413, limit.to_string());
    let fake = serve(vec![refused, responses_text("checkpoint"), responses_text("finished")]);
    let (_tmp, _root, mut a) = long_conversation(&fake, json!({"enabled": false, "keep_recent_tokens": 1500}));
    assert_eq!(a.run_turn(true).unwrap(), ("replied".to_string(), "finished".to_string()));
    assert!(first_text(&a).starts_with(SUMMARIZED));
}

#[test]
fn unknown_spending_stops_a_session_with_a_budget_and_still_does_after_a_restart() {
    // Upstream #585: a call without a price counted as free.
    for summary in [false, true] {
        let first = if summary { responses_text("summary") } else { responses_call("call_1", "true") };
        let fake = serve(vec![first, responses_text("unexpected"), responses_text("unexpected")]);
        let opts = json!({"enabled": summary, "threshold_tokens": 1000, "keep_recent_tokens": 1500});
        let (_tmp, root, mut a) = long_conversation(&fake, opts);
        a.cfg.insert("model".into(), json!("a-model-without-a-price"));
        a.cfg.insert("max_cost_usd".into(), json!(1));
        let (status, why) = a.run_turn(true).unwrap();
        assert_eq!(status, "stopped_max_cost");
        assert_eq!(
            why,
            "Cannot enforce max_cost_usd=1: past spending is unknown. Start a new session with known pricing \
             (pricing_per_token) and a remaining budget. Setting prices now cannot recover past costs."
        );
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
        a.save_meta();
        let mut resumed = agent(&root);
        assert!(resumed.start().unwrap());
        resumed.cfg.insert("max_cost_usd".into(), json!(1));
        resumed.cfg.insert("pricing_per_token".into(), json!({"input": 0.00001, "output": 0.00002}));
        assert_eq!(resumed.run_turn(true).unwrap().0, "stopped_max_cost");
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
    }
}

#[test]
fn unknown_spending_without_a_budget_does_not_stop_the_session() {
    let fake = serve(vec![responses_call("call_1", "true"), responses_text("done")]);
    let (_tmp, root) = session(&fake, json!({"model": "a-model-without-a-price"}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    assert_eq!(a.meta["finish_summary"], "done");
    assert_eq!(a.meta["cost_known"], false);
}

#[test]
fn a_budget_of_zero_allows_no_request_at_all() {
    let fake = serve(vec![responses_text("unexpected")]);
    let opts = json!({"enabled": true, "threshold_tokens": 1000, "keep_recent_tokens": 1500});
    let (_tmp, _root, mut a) = long_conversation(&fake, opts);
    a.cfg.insert("max_cost_usd".into(), json!(0));
    let stopped = ("stopped_max_cost".to_string(), "max_cost_usd=0 reached".to_string());
    assert_eq!(a.run_turn(true).unwrap(), stopped);
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[test]
fn a_summary_in_two_parts_stops_when_the_first_part_used_up_the_budget() {
    let fake = serve(vec![responses_text("updated history"), responses_text("task checkpoint")]);
    let opts = json!({"enabled": true, "threshold_tokens": 1000, "keep_recent_tokens": 1000});
    let (_tmp, _root, mut a) = long_conversation(&fake, opts);
    let output = |id: &str, text: &str, n: usize| {
        [
            json!({"type": "function_call", "call_id": id, "name": "bash", "arguments": "{\"command\": \"cat log\"}"}),
            json!({"type": "function_call_output", "call_id": id, "output": text.repeat(n)}),
        ]
    };
    // one long task of the person: its early part is summarized beside the older history
    a.items.truncate(2);
    a.items.push(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "now this"}]}));
    a.items.extend(output("c1", "a", 14000));
    a.items.extend(output("c2", "b", 1200));
    let original = a.items.clone();
    a.cfg.insert("max_cost_usd".into(), json!(0.00001));
    assert_eq!(a.run_turn(true).unwrap().0, "stopped_max_cost");
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    assert_eq!(a.items, original);
    // without a budget it takes both
    let fake = serve(vec![responses_text("updated history"), responses_text("task checkpoint")]);
    a.cfg.insert("api_base".into(), json!(format!("{}/v1", fake.base)));
    a.cfg.insert("max_cost_usd".into(), Value::Null);
    assert!(a.compact_context(false).unwrap());
    assert_eq!(fake.requests.lock().unwrap().len(), 2);
}

fn compaction_archives(root: &Path) -> Vec<Value> {
    let files = std::fs::read_dir(root.join("log/outputs")).unwrap().map(|e| e.unwrap().path());
    files
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("compaction-"))
        .map(|p| serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap()["items"].clone())
        .collect()
}

#[test]
fn claude_goes_on_after_a_summary_without_the_thinking_of_the_old_history() {
    // Upstream #717: thinking is signed for the history before it, which the summary has replaced.
    let say = |text: &str| anthropic_reply(&[json!({"type": "text", "text": text})], "end_turn");
    let fake = serve(vec![say("checkpoint"), say("task so far"), say("finished")]);
    let config = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base,
        "compaction": {"enabled": true, "threshold_tokens": 1000, "keep_recent_tokens": 100}});
    let (_tmp, root) = session(&fake, config, "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    let progress = json!({"type": "text", "text": "progress"});
    let original = vec![
        json!({"role": "user", "content": [{"type": "text", "text": "x".repeat(8000)}]}),
        json!({"role": "assistant", "content": [{"type": "text", "text": "old answer"}]}),
        json!({"role": "user", "content": [{"type": "text", "text": "go on"}]}),
        json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "recent", "signature": "old-signature"},
            {"type": "redacted_thinking", "data": "old-redaction"}, progress, bash_use(1, "true")]}),
        json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_bash_1",
            "content": "output".repeat(200)}]}),
    ];
    a.items = original.clone();
    a.save_transcript(true).unwrap();
    assert_eq!(a.run_turn(true).unwrap(), ("replied".to_string(), "finished".to_string()));
    let reqs = fake.requests.lock().unwrap().clone();
    let sent = reqs.last().unwrap().body["messages"].to_string();
    assert!(sent.contains("checkpoint") && sent.contains("progress"));
    assert!(!sent.contains("old-signature") && !sent.contains("old-redaction"), "{sent}");
    assert_eq!(a.items[1]["content"], json!([progress, bash_use(1, "true")]));
    assert_eq!(a.items[2], original[4]);
    assert_eq!(compaction_archives(&root), [json!(original)], "the archive keeps everything");
}

#[test]
fn a_rejected_summary_restores_the_history_and_stops_before_paying_again() {
    let refused = || Reply::Status(400, r#"{"error": {"message": "messages.1.content: invalid type"}}"#.into());
    let too_long = || Reply::Status(400, r#"{"error": {"message": "prompt is too long"}}"#.into());
    for mode in ["threshold", "fallback", "overflow"] {
        let mut script = vec![responses_text("checkpoint"), refused(), responses_text("checkpoint"), refused()];
        if mode == "overflow" {
            script.insert(0, too_long());
        }
        let calls = script.len() - 2;
        let fake = serve(script);
        let mut opts = json!({"enabled": mode == "threshold", "keep_recent_tokens": 1500});
        if mode == "threshold" {
            opts["threshold_tokens"] = json!(1000);
        }
        let (_tmp, root, mut a) = long_conversation(&fake, opts);
        a.cfg.insert("max_turns".into(), json!(4));
        if mode == "fallback" {
            a.cfg.insert("context_window".into(), json!(a.context_tokens() + 1000));
        }
        a.save_transcript(true).unwrap();
        let mut expected = a.items.clone();
        expected.push(json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "first follow-up"}]}));
        a.shared.queue_message("first follow-up", vec![]);
        if mode == "overflow" {
            expected.push(json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "during the summary"}]}));
            let shared = a.shared.clone();
            a.observer = Some(Box::new(move |kind, _| {
                if kind == "compaction_start" {
                    shared.queue_message("during the summary", vec![]);
                }
            }));
        }
        let (status, why) = a.run_turn(true).unwrap();
        assert_eq!(fake.requests.lock().unwrap().len(), calls, "{mode}: {why}");
        assert_eq!(status, "error", "{mode}");
        assert_eq!(
            why,
            "The service rejected the compacted conversation. Restored the original and stopped to avoid repeated \
             summary charges. 127.0.0.1 answered HTTP 400: messages.1.content: invalid type.",
            "{mode}"
        );
        assert_eq!(a.items, expected, "{mode}");
        assert_eq!(transcript(&root), expected, "{mode}");
        assert!(!a.edited_pending);
        assert_eq!(a.meta["model_calls"], 1);
        assert!(a.meta["cost_usd"].as_f64().unwrap() > 0.0);
        assert_eq!(compaction_archives(&root).len(), 1);
        let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
        let mut events = journal.lines().map(|l| serde_json::from_str::<Value>(l).unwrap());
        assert_eq!(events.find(|e| e["kind"] == "transcript_revert").unwrap()["reason"], "compaction");
        let mut resumed = agent(&root);
        assert!(resumed.start().unwrap());
        assert!(resumed.items == expected && !resumed.edited_pending, "{mode}");
    }
}

#[test]
fn a_rejected_summary_does_not_make_an_unverified_edit_the_last_good_transcript() {
    let refused = Reply::Status(422, r#"{"error": {"message": "messages.1.content: invalid type"}}"#.into());
    let fake = serve(vec![responses_text("checkpoint"), refused]);
    let opts = json!({"enabled": true, "threshold_tokens": 1000, "keep_recent_tokens": 1500});
    let (_tmp, root, mut a) = long_conversation(&fake, opts);
    a.save_transcript(true).unwrap();
    let accepted = a.items.clone();
    let mut edited = accepted.clone();
    edited.push(json!({"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "unverified edit"}]}));
    std::fs::write(root.join("transcript.json"), json!({"items": edited}).to_string()).unwrap();
    assert_eq!(a.run_turn(false).unwrap().0, "error");
    assert!(a.edited_pending);
    assert_eq!(transcript(&root)[..edited.len()], edited);
    let good = std::fs::read_to_string(root.join(".state/transcript.last_good.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&good).unwrap()["items"], json!(accepted));
}

/// The requests a fake server got: "summary", "rejected" (it held *marker*) or "reply".
fn request_kinds(fake: &Fake, marker: &str) -> Vec<&'static str> {
    let kind = |r: &Req| match &r.body {
        b if b["tools"].as_array().is_none_or(Vec::is_empty) => "summary",
        b if b.to_string().contains(marker) => "rejected",
        _ => "reply",
    };
    fake.requests.lock().unwrap().iter().map(kind).collect()
}

#[test]
fn a_rejected_image_or_reasoning_after_a_summary_is_repaired_without_another_summary() {
    // Upstream #1041: the rejection restored the long history, so every message paid for the same summary again.
    let refused = |text: &str| Reply::Status(400, json!({"error": {"message": text}}).to_string());
    for (provider, marker) in [("openai-responses", "input_image"), ("openai-chat", "reasoning_content")] {
        let chat = provider == "openai-chat";
        let say = if chat { chat_text } else { responses_text };
        let error = if chat { "Invalid reasoning signature" } else { "Invalid image: could not process image" };
        let fake = serve(vec![say("checkpoint"), refused(error), say("ok"), say("ok"), say("ok")]);
        let config = json!({"model": "gpt-6.1-sol", "provider": provider, "max_turns": 4,
            "compaction": {"enabled": true, "threshold_tokens": 5000, "keep_recent_tokens": 500}});
        let (_tmp, root) = session(&fake, config, "unused");
        let mut a = agent(&root);
        a.start().unwrap();
        a.items = if chat {
            vec![
                json!({"role": "user", "content": "old request ".repeat(2000)}),
                json!({"role": "assistant", "content": "old answer"}),
                json!({"role": "user", "content": "recent request ".repeat(200)}),
                json!({"role": "assistant", "content": "recent progress", "reasoning_content": "stale"}),
            ]
        } else {
            let user = |text: String| {
                json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": text}]})
            };
            let mut recent = user("recent request ".repeat(200));
            recent["content"].as_array_mut().unwrap().push(json!({"type": "input_image", "image_url": IMAGE}));
            let answer = json!({"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "old answer"}]});
            vec![user("old request ".repeat(2000)), answer, recent]
        };
        let original = a.items.clone();
        a.save_transcript(true).unwrap();
        for i in 0..3 {
            if i > 0 {
                a.shared.queue_message(&format!("follow up {i}"), vec![]);
            }
            assert_eq!(a.run_turn(true).unwrap(), ("replied".into(), "ok".into()), "{provider} {i}");
        }
        let summaries: Vec<bool> = request_kinds(&fake, marker).iter().map(|k| *k == "summary").collect();
        assert_eq!(summaries, [true, false, false, false, false], "{provider}: the second request was refused");
        let saved = json!(transcript(&root)).to_string();
        assert!(!saved.contains(marker) && saved.contains("recent request") && saved.contains("follow up 2"));
        assert_eq!(compaction_archives(&root), [json!(original)], "the archive keeps everything");
    }
}

#[test]
fn a_summary_drops_the_encrypted_reasoning_of_the_old_history_but_no_tool_call() {
    let fake = serve(vec![responses_text("checkpoint"), responses_call("call_2", "true"), responses_text("ok")]);
    let opts = json!({"enabled": true, "threshold_tokens": 5000, "keep_recent_tokens": 1200});
    let (_tmp, root, mut a) = long_conversation(&fake, opts);
    let old = json!({"type": "reasoning", "summary": [], "encrypted_content": "old prefix"});
    let call = json!({"type": "function_call", "call_id": "call_1", "name": "bash",
        "arguments": r#"{"command": "echo progress"}"#});
    let result = json!({"type": "function_call_output", "call_id": "call_1", "output": "result".repeat(200)});
    let user =
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go on ".repeat(700)}]});
    a.items.extend([user, old.clone(), call.clone(), result.clone()]);
    a.save_transcript(true).unwrap();
    assert_eq!(a.run_turn(true).unwrap(), ("replied".into(), "ok".into()));
    let requests = fake.requests.lock().unwrap().clone();
    assert!(requests[1..].iter().all(|r| !r.body["input"].to_string().contains("old prefix")));
    let saved = transcript(&root);
    assert!(saved.contains(&call) && saved.contains(&result), "{saved:?}");
    assert!(compaction_archives(&root)[0].as_array().unwrap().contains(&old));
}

#[test]
fn a_summary_the_service_rejected_is_not_paid_for_again_until_the_model_changes() {
    let refused = |text: &str| Reply::Status(400, json!({"error": {"message": text}}).to_string());
    for switch_model in [false, true] {
        let mut script =
            vec![responses_text("checkpoint"), refused("Invalid image"), refused("messages.1.content: invalid type")];
        if switch_model {
            script.push(responses_text("checkpoint"));
        }
        script.push(responses_text("ok"));
        let fake = serve(script);
        let opts = json!({"enabled": true, "threshold_tokens": 5000, "keep_recent_tokens": 2500});
        let (_tmp, root, mut a) = long_conversation(&fake, opts);
        a.items.push(json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "look"}, {"type": "input_image", "image_url": IMAGE}]}));
        a.save_transcript(true).unwrap();
        let original = a.items.clone();
        assert_eq!(a.run_turn(true).unwrap().0, "error");
        assert_eq!(request_kinds(&fake, "input_image"), ["summary", "rejected", "reply"]);
        assert_eq!(transcript(&root), original, "the images are back");
        drop(a);
        let mut resumed = agent(&root);
        assert!(resumed.start().unwrap());
        resumed.shared.queue_message("try again", vec![]);
        if switch_model {
            resumed.cfg.insert("model".into(), json!("other-model"));
        }
        assert_eq!(resumed.run_turn(true).unwrap(), ("replied".into(), "ok".into()));
        let kinds: &[&str] = if switch_model { &["summary", "rejected"] } else { &["rejected"] };
        assert_eq!(request_kinds(&fake, "input_image")[3..], *kinds, "(a request with the image)");
        assert!(!resumed.meta.contains_key("rejected_compaction"));
    }
}

#[test]
fn an_accepted_request_allows_the_next_summary() {
    let fake = serve(vec![
        responses_text("checkpoint"),
        responses_call("call_1", "true"),
        responses_text("checkpoint"),
        responses_text("finished"),
    ]);
    let opts = json!({"enabled": true, "threshold_tokens": 1000, "keep_recent_tokens": 1500});
    let (_tmp, _root, mut a) = long_conversation(&fake, opts);
    let shared = a.shared.clone();
    a.observer = Some(Box::new(move |kind, _| {
        if kind == "tool_start" {
            shared.queue_message(&format!("next request {}", "z".repeat(6000)), vec![]);
        }
    }));
    assert_eq!(a.run_turn(false).unwrap(), ("done".to_string(), "finished".to_string()));
    let summaries: Vec<bool> =
        fake.requests.lock().unwrap().iter().map(|r| r.body["tools"].as_array().is_none_or(Vec::is_empty)).collect();
    assert_eq!(summaries, [true, false, true, false]);
}

const IMAGE: &str = "data:image/png;base64,iVBORw0KGgo=";

#[test]
fn chat_422_that_names_a_message_restores_the_last_accepted_transcript() {
    // Upstream #239: every later request of the session failed the same way.
    let rejection = json!({"error": {"message": "Failed to deserialize the JSON body into the target type: \
        messages[2]: missing field `tool_call_id` at line 1 column 153954"}});
    let fake = serve(vec![chat_text("first"), Reply::Status(422, rejection.to_string()), chat_text("recovered")]);
    let (_tmp, root) = session(&fake, json!({"model": "some-model", "provider": "openai-chat"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("hello", vec![], true).unwrap().0, "replied");
    let mut items = transcript(&root);
    items.push(json!({"role": "tool", "content": "result without an id"}));
    std::fs::write(root.join("transcript.json"), json!({"items": items}).to_string()).unwrap();
    assert_eq!(a.submit("again", vec![], true).unwrap(), ("replied".to_string(), "recovered".to_string()));
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert!(reqs[2].body["messages"].to_string().contains("HTTP 422"));
    assert!(!transcript(&root).iter().any(|i| i["role"] == "tool"));
    assert_eq!(journal_kinds(&root).iter().filter(|k| *k == "transcript_revert").count(), 1);
    assert_eq!(a.meta["transcript_edit_pending"], false);
}

#[test]
fn a_schema_error_that_names_image_url_is_not_a_rejected_image() {
    let message = "messages[1]: unknown variant `input_text`, expected one of `text`, `image_url`, `file`";
    let fake = serve(vec![Reply::Status(422, json!({"error": {"message": message}}).to_string()), chat_text("no")]);
    let (_tmp, root) = session(&fake, json!({"model": "some-model", "provider": "openai-chat"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    a.items.push(json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": IMAGE}}]}));
    a.save_transcript(true).unwrap();
    assert_eq!(a.run_turn(true).unwrap().0, "error");
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    assert_eq!(transcript(&root)[0]["content"][0]["image_url"]["url"], IMAGE);
    let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap_or_default();
    assert!(!journal.contains("image_strip"), "{journal}");

    // an error about the image itself still drops the attachments
    let invalid = json!({"error": {"message": "Invalid image: cannot be decoded"}}).to_string();
    let fake = serve(vec![Reply::Status(400, invalid), chat_text("went on")]);
    let (_tmp, root) = session(&fake, json!({"model": "some-model", "provider": "openai-chat"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    a.items.push(json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": IMAGE}}]}));
    a.save_transcript(true).unwrap();
    assert_eq!(a.run_turn(true).unwrap(), ("replied".to_string(), "went on".to_string()));
    assert!(journal_kinds(&root).contains(&"image_strip".to_string()));
}

#[test]
fn a_stream_that_rejects_an_image_is_recovered_and_the_session_stays_usable() {
    // Upstream #793: "Could not process image" inside an HTTP 200 stream was retried with the same image.
    let refusal = json!({"error": {"type": "invalid_request_error", "message": "Could not process image"}});
    let fake = serve(vec![Reply::Sse(sse(&[refusal])), chat_text("accepted"), chat_text("again")]);
    let (_tmp, root) = session(&fake, json!({"model": "some-model", "provider": "openai-chat"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    let image = json!({"type": "input_image", "image_url": IMAGE});
    assert_eq!(a.submit("keep this text", vec![image], true).unwrap(), ("replied".to_string(), "accepted".to_string()));
    assert_eq!(agent(&root).run().unwrap(), 0);
    let sent: Vec<String> = fake.requests.lock().unwrap().iter().map(|r| r.body["messages"].to_string()).collect();
    let with_image: Vec<bool> = sent.iter().map(|m| m.contains("image_url")).collect();
    assert_eq!(with_image, [true, false, false]);
    assert!(sent.iter().all(|m| m.contains("keep this text")));
}

/// The argument names of bash in a request, and the required ones.
fn bash_arguments(body: &Value) -> (Vec<String>, Value) {
    let tool = &body["tools"][0];
    let tool = tool.get("function").unwrap_or(tool);
    let schema = tool.get("parameters").or_else(|| tool.get("input_schema")).unwrap();
    (schema["properties"].as_object().unwrap().keys().cloned().collect(), schema["required"].clone())
}

#[test]
fn a_headless_run_does_not_ask_for_command_descriptions() {
    // Upstream #795: nobody reads them there.
    for (provider, reply) in [
        ("openai-responses", responses_text("Done.")),
        ("openai-chat", chat_text("Done.")),
        ("anthropic", anthropic_reply(&[json!({"type": "text", "text": "Done."})], "end_turn")),
    ] {
        let fake = serve(vec![reply]);
        let (_tmp, root) =
            session(&fake, json!({"model": "some-model", "provider": provider, "progress_updates": true}), "t");
        assert_eq!(agent(&root).run().unwrap(), 0);
        let (names, required) = bash_arguments(&fake.requests.lock().unwrap()[0].body);
        assert_eq!((names, required), (vec!["command".into(), "timeout_s".into()], json!(["command"])), "{provider}");
    }
}

#[test]
fn a_resumed_session_follows_the_interface_it_is_in_now() {
    let fake = serve(vec![responses_text("First"), responses_text("Second"), responses_text("Third")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    std::fs::write(root.join("session.json"), "{}").unwrap();
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("interactive", vec![], true).unwrap().1, "First");
    let script = freehand::cli::run_headless(&root, false, Some("script"), &serde_json::Map::new());
    assert_eq!(script, (0, "Second".to_string()));
    assert_eq!(a.submit("again", vec![], true).unwrap(), ("replied".to_string(), "Third".to_string()));
    let asked: Vec<bool> = fake.requests.lock().unwrap().iter().map(|r| bash_arguments(&r.body).0.len() == 3).collect();
    assert_eq!(asked, [true, false, true]);
}

const PING: &str = "event: ping\ndata: {\"type\": \"ping\"}\n\n";
const COMMENT: &str = ": keep-alive\n\n";

#[test]
fn a_stream_of_only_keepalives_times_out_and_is_retried() {
    // Upstream #483: each keep-alive reset the idle timeout, so the call neither failed nor was retried.
    let start = sse(&[json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant",
        "model": "claude-opus-5-5", "content": [], "usage": {"input_tokens": 1, "output_tokens": 1}}})]);
    let half = sse(&[json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": "half a "}}]})]);
    let created = sse(&[json!({"type": "response.created", "response": {"id": "resp_0"}})]);
    let beat = "event: keepalive\ndata: {\"type\": \"keepalive\", \"sequence_number\": 7}\n\n";
    let claude = || anthropic_reply(&[json!({"type": "text", "text": "done"})], "end_turn");
    let cases = [
        ("anthropic", start.clone(), PING, claude()),
        ("anthropic", start, COMMENT, claude()),
        ("openai-chat", half, COMMENT, chat_text("done")),
        ("openai-responses", created.clone(), COMMENT, responses_text("done")),
        ("openai-responses", created, beat, responses_text("done")),
    ];
    // at the same time: each waits for its limit
    let running = cases.map(|(p, head, beat, reply)| std::thread::spawn(move || stalls_once(p, head, beat, reply)));
    for case in running {
        case.join().unwrap();
    }
}

fn stalls_once(provider: &str, head: String, beat: &'static str, reply: Reply) {
    let fake = serve(vec![Reply::Stall { head, beat }, reply]);
    let mut config = json!({"model": "some-model", "provider": provider, "stream_idle_timeout_ms": 500});
    if provider == "anthropic" {
        config["api_base"] = json!(fake.base);
    }
    let (_tmp, root) = session(&fake, config, "t");
    let mut a = agent(&root);
    let retries = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let seen = retries.clone();
    a.observer = Some(Box::new(move |kind, data| {
        if kind == "retry" {
            seen.lock().unwrap().push(data["detail"].as_str().unwrap().to_string());
        }
    }));
    assert_eq!(a.run().unwrap(), 0, "{provider}");
    assert_eq!(a.meta["finish_summary"], "done");
    assert_eq!(fake.hung_up.load(std::sync::atomic::Ordering::SeqCst), 1, "{provider}: the connection was closed");
    assert!(!json!(transcript(&root)).to_string().contains("half a "));
    let why = "the service did not answer in time (only keep-alives and no reply data for 2 s)";
    assert_eq!(retries.lock().unwrap()[0], why, "{provider}");
}

#[test]
fn a_slow_reply_between_keepalives_is_not_cut() {
    // Each part comes well within the limit (4 x 300 ms = 1.2 s); the whole reply, 11 parts 150 ms apart, takes
    // longer than it.
    let Reply::Sse(reply) =
        anthropic_reply(&["slow ", "but ", "all ", "there"].map(|t| json!({"type": "text", "text": t})), "end_turn")
    else {
        unreachable!()
    };
    let parts: Vec<String> = reply.split_inclusive("\n\n").map(str::to_string).collect();
    let fake = serve(vec![Reply::Slow { parts, beat: PING }]);
    let config = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base,
        "stream_idle_timeout_ms": 300});
    let (_tmp, root) = session(&fake, config, "t");
    let mut a = agent(&root);
    let began = Instant::now();
    assert_eq!(a.run().unwrap(), 0);
    assert!(
        began.elapsed() > Duration::from_millis(1200),
        "the reply has to outlast the limit for this to show anything"
    );
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    assert!(a.meta["finish_summary"].as_str().unwrap().ends_with("there"));
}

/// A second Agent on the same session folder stands for another process: each takes the session's lock on a file
/// descriptor of its own.
fn free(root: &Path) -> bool {
    freehand::util::FileLock::try_exclusive(&root.join(".state/session.lock")).unwrap().is_some()
}

/// The last line of every message of the person.
fn said_by_the_person(root: &Path) -> Vec<String> {
    transcript(root)
        .iter()
        .filter(|i| i["role"] == "user")
        .map(|i| i["content"][0]["text"].as_str().unwrap().lines().last().unwrap().to_string())
        .collect()
}

/// Stop the turn as its first command starts.
fn stop_at_the_first_command(a: &mut Agent) {
    let shared = a.shared.clone();
    a.observer = Some(Box::new(move |kind, _| {
        if kind == "tool_start" {
            shared.cancel();
        }
    }));
}

#[test]
fn submit_tidies_a_stopped_turn_itself() {
    // Upstream #497: the caller saved the stopped turn after the session lock was free again.
    let fake = serve(vec![responses_call("call_1", "sleep 30")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    stop_at_the_first_command(&mut a);
    assert!(matches!(a.submit("run a command", vec![], true), Err(TurnError::Cancelled)));
    assert_eq!(journal_kinds(&root).iter().filter(|k| *k == "interrupt").count(), 1);
    let items = transcript(&root);
    let outputs: Vec<&Value> =
        items.iter().filter(|i| i["type"] == "function_call_output").map(|i| &i["output"]).collect();
    assert_eq!(outputs, ["[interrupted by the user before this finished]"]);
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(root.join(".state/meta.json")).unwrap()).unwrap();
    assert_eq!(meta["status"], "idle");
    assert!(free(&root));
}

#[test]
fn output_shared_between_turns_goes_after_what_another_window_did() {
    let fake = serve(vec![responses_text("hi")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let (mut here, mut there) = (agent(&root), agent(&root));
    here.start().unwrap();
    there.start().unwrap();
    assert_eq!(there.submit("hello from the other window", vec![], true).unwrap().1, "hi");
    here.add_user_context("I ran this command myself:\n$ true").unwrap();
    assert_eq!(said_by_the_person(&root), ["hello from the other window", "$ true"]);
    assert!(!journal_kinds(&root).contains(&"transcript_edit".to_string()), "their turn is not an edit by hand");
}

#[test]
fn the_cleanup_of_a_stopped_turn_runs_under_the_session_lock() {
    let fake = serve(vec![responses_call("call_1", "sleep 30")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    stop_at_the_first_command(&mut a);
    let mut was_free = vec![];
    let result = a.submit_with("run a command", vec![], true, true, |a| {
        was_free.push(free(&a.h));
        a.interrupted();
    });
    assert!(matches!(result, Err(TurnError::Cancelled)));
    assert_eq!(was_free, [false]);
    assert!(free(&root));
}

#[test]
fn output_is_not_shared_into_a_turn_another_window_is_running() {
    let fake = serve(vec![responses_text("hi")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    a.submit("hello", vec![], true).unwrap();
    let before = transcript(&root);
    let lock = freehand::util::FileLock::try_exclusive(&root.join(".state/session.lock")).unwrap().unwrap();
    assert!(matches!(a.add_user_context("not now"), Err(TurnError::SessionBusy(_))));
    assert_eq!(transcript(&root), before);
    drop(lock);
    a.add_user_context("now").unwrap();
    assert_eq!(said_by_the_person(&root), ["hello", "now"]);
}

#[test]
fn a_turn_stopped_before_it_began_keeps_what_another_window_did() {
    let fake = serve(vec![responses_text("hi")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let (mut here, mut there) = (agent(&root), agent(&root));
    here.start().unwrap();
    there.start().unwrap();
    there.submit("hello from the other window", vec![], true).unwrap();
    here.shared.cancel(); // in the moment before the turn takes the lock
    assert!(matches!(here.submit("never sent", vec![], false), Err(TurnError::Cancelled)));
    assert_eq!(said_by_the_person(&root), ["hello from the other window"]);
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
}

#[test]
fn a_message_stopped_on_the_command_line_is_tidied_once() {
    let home = setup();
    let fake = serve(vec![responses_text("first"), responses_call("call_1", "sleep 30")]);
    let config = json!({"api_base": format!("{}/v1", fake.base), "api_key_env": KEY_ENV, "model": "gpt-6.1-sol"});
    let work = tempfile::tempdir().unwrap();
    let d = freehand::session::create(Some(work.path()), true, config.as_object().unwrap(), true).unwrap();
    let mut a = agent(&d);
    a.start().unwrap();
    a.submit("say first", vec![], true).unwrap();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
        .args(["-p", "run a command", "--resume", &d.file_name().unwrap().to_string_lossy()])
        .current_dir(work.path())
        .env("FREEHAND_HOME", home)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let t0 = Instant::now();
    while !journal_kinds(&d).contains(&"tool_call".to_string()) && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: a signal to the child this test started and has not waited for.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    let kinds = journal_kinds(&d);
    assert_eq!(kinds.iter().filter(|k| *k == "interrupt").count(), 1);
    assert_eq!(kinds.last().unwrap(), "finish");
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(d.join(".state/meta.json")).unwrap()).unwrap();
    assert_eq!(meta["status"], "interrupted");
}

const OPENAI: &str = "sk-openai-made-up";

/// A session as the command line creates it, and its first turn.
fn first_turn(config: Value) -> (PathBuf, (String, String)) {
    setup();
    freehand::runtime::auth::Store::default().set_api_key("OPENAI_API_KEY", Some(OPENAI)).unwrap();
    let work = tempfile::tempdir().unwrap();
    let d = freehand::session::create(Some(work.path()), true, config.as_object().unwrap(), true).unwrap();
    let mut a = agent(&d);
    a.start().unwrap();
    let said = a.submit("hi", vec![], true).unwrap();
    (d, said)
}

fn saved_config(d: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(d.join("config.json")).unwrap()).unwrap()
}

#[test]
fn another_address_is_not_sent_the_openai_key() {
    // Upstream #498: an api_base without a key variable got OPENAI_API_KEY, a key of another service.
    for (provider, reply) in [("openai-chat", chat_text("ok")), ("openai-responses", responses_text("ok"))] {
        let fake = serve(vec![reply]);
        let base = format!("{}/v1", fake.base);
        let (d, said) = first_turn(json!({"provider": provider, "api_base": base, "model": "some-model"}));
        assert_eq!(said, ("replied".to_string(), "ok".to_string()), "a local server that needs no key still answers");
        assert_eq!(fake.requests.lock().unwrap()[0].header("authorization"), None, "{provider}");
        assert_eq!(saved_config(&d)["api_key_env"], Value::Null);
    }
}

#[test]
fn another_address_is_sent_the_key_that_is_named_for_it() {
    for (env, key) in [(KEY_ENV, KEY), ("OPENAI_API_KEY", OPENAI)] {
        let fake = serve(vec![chat_text("ok")]);
        let config = json!({"provider": "openai-chat", "api_base": format!("{}/v1", fake.base), "model": "some-model",
            "api_key_env": env});
        first_turn(config);
        let sent = fake.requests.lock().unwrap()[0].header("authorization").unwrap().to_string();
        let real = std::env::var(env).unwrap_or(key.to_string());
        assert!(sent == format!("Bearer {real}"), "{env} signs the request");
    }
}

#[test]
fn a_saved_session_without_a_key_name_does_not_fall_back_to_the_openai_key() {
    let fake = serve(vec![chat_text("first"), chat_text("second")]);
    let config = json!({"provider": "openai-chat", "api_base": format!("{}/v1", fake.base), "model": "some-model"});
    let (d, _) = first_turn(config);
    let mut cfg = saved_config(&d);
    cfg.as_object_mut().unwrap().shift_remove("api_key_env"); // the runtime's default used to stand in for it
    std::fs::write(d.join("config.json"), cfg.to_string()).unwrap();
    let mut a = agent(&d);
    a.start().unwrap();
    a.submit("again", vec![], true).unwrap();
    assert_eq!(a.cfg["api_key_env"], Value::Null);
    assert_eq!(fake.requests.lock().unwrap()[1].header("authorization"), None);
}

#[test]
fn a_rejected_request_that_carried_no_key_says_how_to_name_one() {
    let fake = serve(vec![Reply::Status(401, r#"{"error": {"message": "missing bearer token"}}"#.into())]);
    let config = json!({"provider": "openai-chat", "api_base": format!("{}/v1", fake.base), "model": "some-model"});
    let (_, (status, said)) = first_turn(config);
    assert_eq!(status, "error");
    assert_eq!(
        said,
        "127.0.0.1 asked for an API key and none was sent (HTTP 401): missing bearer token. Name the variable that \
         holds the key for this address with --api-key-env (or \"api_key_env\" in config.json)."
    );

    // the Messages provider stops before it sends anything
    let fake = serve(vec![]);
    let (_, (_, said)) =
        first_turn(json!({"provider": "anthropic", "api_base": fake.base.clone(), "model": "claude-opus-5-5"}));
    assert!(said.contains("name the variable that holds the key for this address (\"api_key_env\")"), "{said}");
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[test]
fn a_key_variable_that_is_not_set_is_not_called_a_rejected_key() {
    // Upstream #1406: no key was sent, and the error said to check the key.
    let fake = serve(vec![Reply::Status(401, r#"{"error": {"message": "Invalid API Key."}}"#.into())]);
    let (_, (status, said)) = first_turn(json!({"provider": "openai-chat", "api_base": format!("{}/v1", fake.base),
        "model": "some-model", "api_key_env": "FH_MISSING_KEY"}));
    assert_eq!(status, "error");
    assert_eq!(
        said,
        "127.0.0.1 asked for an API key and none was available (HTTP 401): Invalid API Key. $FH_MISSING_KEY is not set \
         in Freehand's environment. Set it where Freehand starts, or save a key with `freehand login`."
    );
    assert_eq!(fake.requests.lock().unwrap()[0].header("authorization"), None);

    // the key itself, written where its variable's name belongs, is not repeated in the history
    let fake = serve(vec![Reply::Status(401, r#"{"error": {"message": "No key."}}"#.into())]);
    let (d, (_, said)) = first_turn(json!({"provider": "openai-chat", "api_base": format!("{}/v1", fake.base),
        "model": "some-model", "api_key_env": "sk-pasted-by-mistake"}));
    assert!(said.contains("No key. The configured key variable is not set in Freehand's environment."), "{said}");
    assert!(!std::fs::read_to_string(d.join("log/journal.jsonl")).unwrap().contains("sk-pasted"));
}

#[test]
fn listing_models_at_another_address_does_not_send_the_openai_key() {
    let list = || Reply::Status(200, r#"{"data": [{"id": "m1"}]}"#.into());
    let fake = serve(vec![list(), list()]);
    let home = tempfile::tempdir().unwrap();
    let models = |settings: Value| {
        std::fs::write(home.path().join("config.json"), settings.to_string()).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
            .arg("models")
            .env("FREEHAND_HOME", home.path())
            .env("OPENAI_API_KEY", OPENAI)
            .env(KEY_ENV, KEY)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "m1\n");
    };
    let base = format!("{}/v1", fake.base);
    models(json!({"provider": "openai-chat", "api_base": base}));
    models(json!({"provider": "openai-chat", "api_base": base, "api_key_env": KEY_ENV}));
    let reqs = fake.requests.lock().unwrap().clone();
    let sent: Vec<Option<&str>> = reqs.iter().map(|r| r.header("authorization")).collect();
    assert_eq!(sent, [None, Some(&*format!("Bearer {KEY}"))]);
}

const OTHER: &str = "sk-other-made-up";

#[test]
fn listing_anthropic_models_at_another_address_needs_a_key_named_for_it() {
    // Upstream #913: nothing is asked of another address without a key that the config names for it.
    let list = Reply::Status(200, r#"{"data": [{"id": "gw-claude", "display_name": "GW Claude"}]}"#.into());
    let fake = serve(vec![list]);
    let home = tempfile::tempdir().unwrap();
    let models = |settings: Value, other: Option<&str>| {
        std::fs::write(home.path().join("config.json"), settings.to_string()).unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"));
        command.arg("models").env("FREEHAND_HOME", home.path()).env_remove("OTHER_API_KEY");
        command.env("ANTHROPIC_API_KEY", "sk-ant-made-up").env("ANTHROPIC_AUTH_TOKEN", "sk-ant-made-up");
        if let Some(key) = other {
            command.env("OTHER_API_KEY", key);
        }
        command.output().unwrap()
    };
    let named = json!({"provider": "anthropic", "api_base": fake.base, "api_key_env": "OTHER_API_KEY"});
    let unnamed = json!({"provider": "anthropic", "api_base": fake.base});
    for (settings, said) in [
        (unnamed, "Name the variable that holds the key for this address (\"api_key_env\" in config.json).\n"),
        (named.clone(), "Set OTHER_API_KEY.\n"),
    ] {
        let out = models(settings, None);
        assert_eq!(String::from_utf8_lossy(&out.stderr), said);
        assert_eq!(out.status.code(), Some(1));
    }
    assert!(fake.requests.lock().unwrap().is_empty());
    let out = models(named, Some(OTHER));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "gw-claude  (GW Claude)\n", "{out:?}");
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].header("x-api-key"), Some(OTHER));
    assert_eq!(reqs[0].header("authorization"), None);
}

/// `freehand ARGS` against `fake` in a home of its own, with `key` in the variable OTHER_API_KEY.
fn with_other_key(fake: &Fake, saved: Option<&str>, key: Option<&str>, args: &[&str]) -> std::process::Output {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let base = format!("{}/v1", fake.base);
    let config = json!({"provider": "openai-chat", "model": "fake", "api_base": base, "api_key_env": "OTHER_API_KEY"});
    std::fs::write(home.path().join("config.json"), config.to_string()).unwrap();
    if let Some(value) = saved {
        let auth = json!({"api_keys": {"OTHER_API_KEY": value}});
        std::fs::write(home.path().join("auth.json"), auth.to_string()).unwrap();
    }
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"));
    command.args(args).current_dir(work.path()).env("FREEHAND_HOME", home.path()).env_remove("OTHER_API_KEY");
    if let Some(value) = key {
        command.env("OTHER_API_KEY", value);
    }
    command.output().unwrap()
}

#[test]
fn white_space_around_a_key_is_not_sent() {
    // Upstream #667: a key pasted with its line end.
    let value = format!("  {OTHER}\r\n");
    for (saved, env) in [(Some(value.as_str()), None), (None, Some(value.as_str()))] {
        let fake = serve(vec![chat_text("ok")]);
        let out = with_other_key(&fake, saved, env, &["-p", "hi"]);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n", "{}", String::from_utf8_lossy(&out.stderr));
        let reqs = fake.requests.lock().unwrap().clone();
        assert_eq!(reqs[0].header("authorization"), Some(&*format!("Bearer {OTHER}")));
    }
}

#[test]
fn a_malformed_key_is_named_but_never_shown_or_sent() {
    for value in [format!("{OTHER}\ninvalid"), format!("{OTHER}\u{e9}"), " ".to_string()] {
        for args in [&["-p", "hi"][..], &["models"]] {
            let fake = serve(vec![]);
            let out = with_other_key(&fake, None, Some(&value), args);
            let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {said}");
            let problem = "Invalid API key for OTHER_API_KEY; check the value for unexpected characters.";
            assert!(said.contains(problem), "{args:?}: {said}");
            assert!(!said.contains(OTHER) && !said.contains("NeedLogin"), "{args:?}: {said}");
            assert!(fake.requests.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn the_aimlapi_preset_signs_in_with_its_own_key_and_address() {
    // Upstream #253: an OpenAI-compatible service listed next to OpenRouter.
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let login = |args: &[&str]| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_freehand"))
            .arg("login")
            .args(args)
            .env("FREEHAND_HOME", home.path())
            .env_remove("AIMLAPI_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"aimlapi-key-never-shown\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let said = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        assert!(!said.contains("aimlapi-key-never-shown"), "{said}");
        said
    };
    let settings = || saved_config(home.path());
    assert!(login(&["aimlapi"]).contains("New sessions use AI/ML API"));
    assert_eq!(settings()["provider"], "openai-chat");
    assert_eq!(settings()["api_base"], "https://api.aimlapi.com/v1");
    assert_eq!(settings()["api_key_env"], "AIMLAPI_API_KEY");
    assert_eq!(settings()["model"], "anthropic/claude-opus-5.5");

    // another service is already the default: it stays, unless --default is passed
    std::fs::remove_file(home.path().join("config.json")).unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"api_keys": {"OPENAI_API_KEY": "sk-made-up"}}"#).unwrap();
    assert!(login(&["aimlapi"]).contains("freehand login aimlapi --default"));
    assert!(!home.path().join("config.json").exists() || settings()["provider"] != "openai-chat");
    login(&["aimlapi", "--default"]);
    assert_eq!(settings()["api_base"], "https://api.aimlapi.com/v1");

    let names: Vec<&str> = freehand::session::services().iter().map(|s| s.name).collect();
    let at = |name: &str| names.iter().position(|n| *n == name);
    assert_eq!(at("aimlapi"), at("openrouter").map(|i| i + 1));
}

#[test]
fn a_resumed_session_given_a_model_gets_that_models_context_window() {
    // Upstream #934: the status line and compaction went on with the window the session was saved with.
    let fake = serve(vec![responses_text("first"), responses_call("c1", "true"), responses_text("second")]);
    let config = json!({"model": "gpt-6.1-sol", "context_window": 500000});
    let (_tmp, root) = session(&fake, config, "task");
    assert_eq!(agent(&root).run().unwrap(), 0);
    let overrides = json!({"model": "gpt-6-sol"}).as_object().unwrap().clone();
    let (rc, reply) = freehand::cli::run_headless(&root, false, Some("again"), &overrides);
    assert_eq!((rc, reply.as_str()), (0, "second"));
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[2].body["model"], "gpt-6-sol");
    let notes: Vec<Value> =
        reqs[2].body["input"].as_array().unwrap().iter().filter(|i| i["role"] == "developer").cloned().collect();
    assert!(notes[0].to_string().contains(" / 500,000 tokens"), "the first run's note stays: {notes:?}");
    assert!(notes.last().unwrap().to_string().contains(" / 272,000 tokens"), "{notes:?}");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(root.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["model"], "gpt-6.1-sol", "for this run only");
}

/// A response of a reasoning item with this number and a command.
fn reasoned_call(n: usize, command: &str) -> Vec<Value> {
    let args = json!({"command": command, "description": "Run a test command"}).to_string();
    vec![
        json!({"type": "reasoning", "id": format!("rs_{n}"), "summary": [], "encrypted_content": format!("enc_{n}")}),
        json!({"type": "function_call", "id": format!("fc_{n}"), "call_id": format!("call_{n}"), "name": "bash",
               "arguments": args}),
    ]
}

fn responses_reply(output: Vec<Value>, removed: Option<&str>) -> Reply {
    let mut events: Vec<Value> = output
        .into_iter()
        .enumerate()
        .map(|(i, item)| json!({"type": "response.output_item.done", "output_index": i, "item": item}))
        .collect();
    let mut response = json!({"status": "completed", "model": "gpt-6.1-sol", "usage": usage()});
    if let Some(id) = removed {
        response["input_transformations"] =
            json!([{"type": "reasoning", "id": id, "action": "removed", "reason": "prefix_mismatch"}]);
    }
    events.push(json!({"type": "response.completed", "response": response}));
    Reply::Sse(sse(&events))
}

/// A command that changes transcript.json with this Python statement; `t` is the transcript.
fn edit_transcript(statement: &str) -> String {
    format!(
        "python3 -c \"import json, os; p = os.environ['FREEHAND_SESSION'] + '/transcript.json'; \
         t = json.load(open(p)); {statement}; json.dump(t, open(p, 'w'))\""
    )
}

#[test]
fn an_image_the_model_appends_goes_after_the_output_of_its_turn() {
    // Upstream #237: the image went before this turn's reasoning, which was then no longer valid for its prefix.
    let view = edit_transcript(&format!(
        "t['items'].append({{'role': 'user', 'content': [{{'type': 'input_image', 'image_url': \
         'data:image/png;base64,{PNG_B64}'}}]}})"
    ));
    let fake = serve(vec![
        responses_reply(reasoned_call(1, &view), None),
        responses_reply(reasoned_call(2, &view), None),
        responses_text("seen"),
    ]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "look");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 0);
    assert_eq!(a.meta["transcript_edits"], 2);
    let reqs = fake.requests.lock().unwrap().clone();
    let inputs: Vec<&Vec<Value>> = reqs.iter().map(|r| r.body["input"].as_array().unwrap()).collect();
    assert_eq!(inputs.len(), 3);
    for (n, pair) in inputs.windows(2).enumerate() {
        let (before, sent) = (pair[0], pair[1]);
        assert_eq!(&sent[..before.len()], &before[..], "the earlier request is a prefix of this one");
        let new = &sent[before.len()..];
        assert_eq!(new[0]["encrypted_content"], format!("enc_{}", n + 1));
        assert_eq!((&new[1]["type"], &new[2]["type"]), (&json!("function_call"), &json!("function_call_output")));
        assert_eq!(new[3]["content"][0]["type"], "input_image");
    }
}

#[test]
fn the_order_of_an_added_image_depends_on_the_edit_not_on_its_caption() {
    for (length, edit) in [(400, "append"), (401, "append"), (10, "mixed"), (10, "rewrite")] {
        let fake = serve(vec![]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
        let mut a = agent(&root);
        a.start().unwrap();
        let first = json!({"role": "user", "content": "check the screenshot"});
        a.items = vec![first.clone()];
        a.save_transcript(true).unwrap();
        let tail = json!({"type": "reasoning", "id": "rs_1"});
        a.items.push(tail.clone());
        let image = json!({"role": "user", "content": [{"type": "input_text", "text": "x".repeat(length)},
            {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}]});
        let note = json!({"role": "user", "content": "separate message"});
        let edited = match edit {
            "append" => vec![first.clone(), image.clone()],
            "mixed" => vec![first.clone(), note, image.clone()],
            _ => vec![note, image.clone()],
        };
        std::fs::write(root.join("transcript.json"), json!({"items": edited}).to_string()).unwrap();
        a.load_transcript_if_edited("mid-turn");
        if edit == "append" {
            assert_eq!(a.items, [first, tail, image], "{length}");
            assert!(!a.notes[0].contains("were appended after them"), "{}", a.notes[0]);
            let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
            let event: Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
            assert_eq!(event["viewed"].is_null(), length > 400);
        } else {
            assert_eq!(a.items, [edited, vec![tail]].concat(), "{edit}");
            assert!(a.notes[0].contains("the 1 items of the current turn were appended after them"));
        }
    }
}

#[test]
fn reasoning_the_api_removed_is_not_sent_again() {
    // Upstream #957: after an edit the API leaves out reasoning and says so; each later call sent it again.
    for empty in [false, true] {
        let shorten = edit_transcript("t['items'][0]['content'] = [{'type': 'input_text', 'text': 'short task'}]");
        let second = if empty { vec![] } else { reasoned_call(1, "true") };
        let fake = serve(vec![
            responses_reply(reasoned_call(0, &shorten), None),
            responses_reply(second, Some("rs_0")),
            responses_reply(reasoned_call(2, "true"), None),
            responses_text("finished"),
        ]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "a long task");
        assert_eq!(agent(&root).run().unwrap(), 0);
        let reasoning = |r: &Req| -> Vec<String> {
            let input = r.body["input"].as_array().unwrap();
            input.iter().filter_map(|i| i["encrypted_content"].as_str().map(str::to_string)).collect()
        };
        let sent: Vec<Vec<String>> = fake.requests.lock().unwrap().iter().map(reasoning).collect();
        let kept: &[&str] = if empty { &[] } else { &["enc_1"] };
        assert_eq!(sent, [&[][..], &["enc_0"], kept, &[kept, &["enc_2"]].concat()], "empty reply: {empty}");
        assert!(!transcript(&root).iter().any(|i| i["id"] == "rs_0"));
        assert!(journal_kinds(&root).contains(&"input_transformations".to_string()));
    }
}

fn saved_meta(root: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(root.join(".state/meta.json")).unwrap()).unwrap()
}

/// What the person said in a Responses request, in order.
fn asked_in(req: &Req) -> Vec<String> {
    let input = req.body["input"].as_array().unwrap();
    let said = input.iter().filter(|i| i["role"] == "user").map(|i| i["content"][0]["text"].as_str().unwrap());
    said.map(str::to_string).collect()
}

#[test]
fn a_message_delivered_to_a_request_that_fails_is_on_disk() {
    // Upstream #1150: it was shown as delivered, and gone after a restart.
    let fake = serve(vec![Reply::Status(401, r#"{"error": {"message": "bad key"}}"#.into())]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    a.shared.queue_message("include the report", vec![]);
    assert_eq!(a.submit("check this", vec![], true).unwrap().0, "error");
    assert_eq!(said_by_the_person(&root), ["check this", "include the report"]);
}

#[test]
fn a_turn_that_cannot_be_saved_ends_with_an_error_in_the_history() {
    // Upstream #1152: the error was shown once, and the session still said that the turn was running.
    let fake =
        serve(vec![responses_call("c1", "rm ../session/transcript.json && mkdir -p ../session/transcript.json/x")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    let (status, summary) = a.submit("go", vec![], true).expect("a turn that began ends with a status");
    assert_eq!((status.as_str(), summary.as_str()), ("error", "The turn failed unexpectedly (OSError)."));
    let meta = saved_meta(&root);
    assert_eq!((&meta["status"], &meta["finish_summary"]), (&json!("error"), &json!(summary)));
    let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
    let end: Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!((&end["kind"], &end["turn"], &end["summary"]), (&json!("turn_end"), &json!(1), &json!(summary)));
}

#[test]
fn a_failed_request_is_resumed_after_a_restart_without_another_message() {
    // Upstream #1150.
    let failure = || Reply::Status(401, r#"{"error": {"message": "bad key"}}"#.into());
    let fake = serve(vec![responses_call("c1", "echo once >> ran"), failure(), responses_text("Recovered.")]);
    let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("check this", vec![], true).unwrap().0, "error");
    let turn = a.meta["turn"].as_i64().unwrap();
    assert_eq!(turn, 2);

    let mut reopened = agent(&root);
    reopened.start().unwrap();
    assert!(!reopened.can_resume(1) && reopened.can_resume(turn));
    assert_eq!(reopened.resume(turn).unwrap(), ("replied".to_string(), "Recovered.".to_string()));
    let refused = |r: Result<(String, String), TurnError>| {
        assert!(matches!(r, Err(TurnError::Io(m)) if m == "This failed request is no longer current."));
    };
    refused(reopened.resume(turn));
    refused(a.resume(turn)); // the first window has not seen yet that the other one went on
    assert_eq!(saved_meta(&root)["status"], "idle", "a refused resume leaves the outcome of the last turn");

    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].body["input"], reqs[2].body["input"], "the same request, with the command's result");
    assert_eq!(asked_in(&reqs[2]), ["check this"]);
    assert_eq!(std::fs::read_to_string(tmp.path().join("work/ran")).unwrap(), "once\n");
    let kinds = journal_kinds(&root);
    assert_eq!(kinds.iter().filter(|k| *k == "user").count(), 1);
    assert_eq!(kinds.iter().filter(|k| *k == "turn_resume").count(), 1);
}

/// A Messages stream that breaks off in the middle of its text.
fn cut_anthropic_reply() -> Reply {
    let Reply::Sse(whole) = anthropic_reply(&[json!({"type": "text", "text": "partial"})], "end_turn") else {
        unreachable!()
    };
    Reply::Sse(whole.split("data: {\"type\":\"content_block_stop\"").next().unwrap().to_string())
}

#[test]
fn an_anthropic_stream_cut_after_a_tool_call_is_retried_without_running_it_again() {
    // Upstream #1152: the port reads the stream itself, so this holds without the fix the SDK needed.
    let text = |t: &str| anthropic_reply(&[json!({"type": "text", "text": t})], "end_turn");
    let ran = anthropic_reply(&[bash_use(1, "echo once >> ran")], "tool_use");
    let fake = serve(vec![ran, cut_anthropic_reply(), text("done")]);
    let config = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base,
        "request_max_retries": 0, "stream_max_retries": 1});
    let (tmp, root) = session(&fake, config, "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("start", vec![], true).unwrap(), ("replied".to_string(), "done".to_string()));
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].body, reqs[2].body);
    assert_eq!(std::fs::read_to_string(tmp.path().join("work/ran")).unwrap(), "once\n");
    assert!(!json!(transcript(&root)).to_string().contains("partial"));
}

/// The tool calls the transcript has after a model reply with these `tool_calls` deltas, one list per chunk: the ID and
/// the arguments of each call.
fn streamed_calls(history: &[Value], deltas: &[Value]) -> Vec<(String, String)> {
    let mut chunks: Vec<Value> =
        deltas.iter().map(|d| json!({"choices": [{"index": 0, "delta": {"tool_calls": d}}]})).collect();
    chunks.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}));
    let fake = serve(vec![Reply::Sse(sse(&chunks) + "data: [DONE]\n\n"), chat_text("done")]);
    calls_of(&fake, history)
}

fn calls_of(fake: &Fake, history: &[Value]) -> Vec<(String, String)> {
    let (_tmp, root) = session(fake, json!({"model": "llama3.3", "provider": "openai-chat"}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    a.items = history.to_vec();
    a.save_transcript(true).unwrap();
    assert_eq!(a.submit("go", vec![], true).unwrap(), ("replied".to_string(), "done".to_string()));
    let text = |v: &Value| v.as_str().unwrap().to_string();
    let calls = |i: &Value| i["tool_calls"].as_array().cloned().unwrap_or_default();
    let new: Vec<Value> = transcript(&root)[history.len()..].iter().flat_map(calls).collect();
    assert!(new.iter().all(|c| c["function"]["name"] == "bash"), "{new:?}");
    new.iter().map(|c| (text(&c["id"]), text(&c["function"]["arguments"]))).collect()
}

fn pairs(calls: &[(&str, &str)]) -> Vec<(String, String)> {
    calls.iter().map(|(id, args)| (id.to_string(), args.to_string())).collect()
}

#[test]
fn chat_tool_calls_are_assembled_without_an_index_or_with_null() {
    // Upstream #562.
    let one = streamed_calls(
        &[],
        &[
            json!([{"index": null, "id": "call_1", "type": "function",
                "function": {"name": "bash", "arguments": "{\"command\":"}}]),
            json!([{"function": {"arguments": " \"true 1\"}"}}]),
        ],
    );
    assert_eq!(one, pairs(&[("call_1", r#"{"command": "true 1"}"#)]));
    let two = streamed_calls(
        &[],
        &[
            json!([{"id": "call_a", "function": {"name": "bash", "arguments": "{\"command\":"}},
                {"id": "call_b", "function": {"name": "bash", "arguments": "{\"command\":"}}]),
            json!([{"id": "call_a", "function": {"arguments": " \"true a\"}"}},
                {"id": "call_b", "function": {"arguments": " \"true b\"}"}}]),
        ],
    );
    assert_eq!(two, pairs(&[("call_a", r#"{"command": "true a"}"#), ("call_b", r#"{"command": "true b"}"#)]));
}

#[test]
fn a_new_id_on_a_used_index_is_a_call_of_its_own_and_the_index_gives_the_order() {
    // the older Ollama API sends index 0 for every call
    let call = |id: &str, args: &str| json!([{"index": 0, "id": id, "function": {"name": "bash", "arguments": args}}]);
    let reused = streamed_calls(
        &[],
        &[
            call("call_abc", "{\"command\":\"true a\"}"),
            call("call_def", "{\"command\":"),
            json!([{"index": 0, "function": {"arguments": "\"true b\"}"}}]),
        ],
    );
    assert_eq!(reused, pairs(&[("call_abc", r#"{"command":"true a"}"#), ("call_def", r#"{"command":"true b"}"#)]));
    let ordered = streamed_calls(
        &[],
        &[json!([
            {"index": 1, "id": "second", "function": {"name": "bash", "arguments": "{\"command\":\"true 2\"}"}},
            {"index": 0, "id": "first", "function": {"name": "bash", "arguments": "{\"command\":\"true 1\"}"}}])],
    );
    assert_eq!(ordered, pairs(&[("first", r#"{"command":"true 1"}"#), ("second", r#"{"command":"true 2"}"#)]));
}

#[test]
fn the_ids_given_to_chat_tool_calls_without_one_are_new_in_the_conversation() {
    let history = [
        json!({"role": "user", "content": "before"}),
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_0", "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"true\"}"}}]}),
        json!({"role": "tool", "tool_call_id": "call_0", "content": "ok"}),
    ];
    let call = |n: i64| json!({"name": "bash", "arguments": format!("{{\"command\":\"true {n}\"}}")});
    let ids = |calls: Vec<(String, String)>| calls.into_iter().map(|c| c.0).collect::<Vec<_>>();
    let streamed = streamed_calls(
        &history,
        &[json!([{"index": 0, "id": "call_1", "function": call(1)}, {"index": 1, "function": call(2)},
            {"index": 2, "function": call(3)}])],
    );
    assert_eq!(ids(streamed), ["call_1", "call_2", "call_3"]);

    let message = json!({"role": "assistant", "content": "", "tool_calls": [
        {"id": "call_1", "type": "function", "function": call(1)}, {"type": "function", "function": call(2)}]});
    let whole = json!({"choices": [{"finish_reason": "tool_calls", "message": message}], "usage": {}});
    let fake = serve(vec![Reply::Status(200, whole.to_string()), chat_text("done")]);
    assert_eq!(ids(calls_of(&fake, &history)), ["call_1", "call_2"]);
}

#[test]
fn a_chat_stream_that_does_not_say_which_call_goes_on_is_asked_again() {
    for index in [Value::Null, json!(0)] {
        let start =
            |id: &str| json!({"id": id, "index": index, "function": {"name": "bash", "arguments": "{\"command\":"}});
        let chunk = |calls: Value| json!({"choices": [{"index": 0, "delta": {"tool_calls": calls}}]});
        let events = [
            chunk(json!([start("left"), start("right")])),
            chunk(json!([{"index": index, "function": {"arguments": "\"true a\"}"}}])),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ];
        let fake = serve(vec![Reply::Sse(sse(&events) + "data: [DONE]\n\n"), chat_text("done")]);
        assert_eq!(calls_of(&fake, &[]), [], "no command runs with the arguments of another");
        assert_eq!(fake.requests.lock().unwrap().len(), 2);
    }
}
