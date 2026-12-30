//! What is on disk while a turn runs, a context that is full in the middle of a reply, and errors that no retry can
//! fix, against a fake model server.

mod common;

use common::*;
use freehand::runtime::agent::{Agent, NO_RESULT};
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

fn meta(root: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(root.join(".state/meta.json")).unwrap()).unwrap()
}

/// One reply with several commands.
fn calls(commands: &[(&str, &str)]) -> Reply {
    let mut events: Vec<Value> = commands
        .iter()
        .enumerate()
        .map(|(i, (id, command))| {
            let args = json!({"command": command, "description": "Run a test command"}).to_string();
            json!({"type": "response.output_item.done", "output_index": i, "item": {"type": "function_call",
                "id": format!("fc_{id}"), "call_id": id, "name": "bash", "arguments": args}})
        })
        .collect();
    events.push(json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.1-sol",
        "usage": usage()}}));
    Reply::Sse(sse(&events))
}

/// Run the session until the first event of *kind*, where the process dies.
fn die_at(root: &Path, kind: &'static str) {
    let mut a = agent(root);
    a.observer = Some(Box::new(move |k, _| {
        if k == kind {
            std::panic::resume_unwind(Box::new("killed")); // no message of a panic in the test output
        }
    }));
    assert!(catch_unwind(AssertUnwindSafe(|| a.run())).is_err(), "{kind} never came");
}

fn results(input: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_string();
    let outputs = input.as_array().unwrap().iter().filter(|i| i["type"] == "function_call_output");
    outputs.map(|i| (text(&i["call_id"]), text(&i["output"]))).collect()
}

fn last_input(fake: &Fake) -> Value {
    fake.requests.lock().unwrap().last().unwrap().body["input"].clone()
}

#[test]
fn a_finished_command_is_on_disk_before_the_next_step() {
    // Upstream #685: a process killed in the middle of a turn forgot the commands it had already run.
    let fake = serve(vec![
        responses_text("ready"),
        calls(&[("c1", "printf witness > effect.txt"), ("c2", "true")]),
        responses_text("resumed"),
    ]);
    let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    assert_eq!(agent(&root).run().unwrap(), 0);
    let good = std::fs::read(root.join(".state/transcript.last_good.json")).unwrap();
    die_at(&root, "tool_end");
    assert_eq!(std::fs::read_to_string(tmp.path().join("work/effect.txt")).unwrap(), "witness");
    let raw = std::fs::read(root.join("transcript.json")).unwrap();
    assert_eq!(meta(&root)["transcript_sha"], freehand::util::sha_hex(&raw), "it is no edit of the person");
    let kept = std::fs::read(root.join(".state/transcript.last_good.json")).unwrap();
    assert_eq!(kept, good, "the API has not accepted this state yet");
    assert_eq!(agent(&root).run().unwrap(), 0);
    let sent = results(&last_input(&fake));
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].0 == "c1" && sent[0].1.starts_with("[exit 0"), "{sent:?}");
    assert_eq!(sent[1], ("c2".to_string(), NO_RESULT.to_string()));
    assert_eq!(meta(&root)["transcript_edits"], 0);
}

#[test]
fn the_calls_are_on_disk_before_any_of_them_runs() {
    let fake = serve(vec![
        responses_text("ready"),
        calls(&[("c1", "printf witness > effect.txt")]),
        responses_text("resumed"),
    ]);
    let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    assert_eq!(agent(&root).run().unwrap(), 0);
    die_at(&root, "tool_start");
    assert!(!tmp.path().join("work/effect.txt").exists());
    assert!(transcript(&root).iter().any(|i| i["type"] == "function_call"));
    assert_eq!(agent(&root).run().unwrap(), 0);
    assert_eq!(results(&last_input(&fake)), [("c1".to_string(), NO_RESULT.to_string())]);
}

#[test]
fn opening_a_session_that_runs_elsewhere_leaves_its_open_calls_alone() {
    let fake =
        serve(vec![responses_text("ready"), calls(&[("c1", "true"), ("c2", "true")]), responses_text("resumed")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    assert_eq!(agent(&root).run().unwrap(), 0);
    die_at(&root, "tool_end");
    let before = transcript(&root);
    let lock = freehand::util::FileLock::try_exclusive(&root.join(".state/session.lock")).unwrap().unwrap();
    assert!(agent(&root).start().unwrap());
    assert_eq!(transcript(&root), before);
    drop(lock);
    assert_eq!(agent(&root).run().unwrap(), 0);
    assert_eq!(results(&last_input(&fake)).len(), 2);
}

#[test]
fn a_rejected_edit_keeps_every_command_of_its_batch() {
    let orphan = "{'type': 'function_call_output', 'call_id': 'orphan', 'output': 'invalid edit'}";
    let message = "No tool call found for function call output with call_id orphan.";
    let error = json!({"error": {"code": "validation_error", "message": message}});
    for rewrite in [false, true] {
        let cut = if rewrite { "t['items'] = t['items'][:1]; " } else { "" };
        let edit = format!(
            "python3 -c \"import json, os; p = os.environ['FREEHAND_SESSION'] + '/transcript.json'; \
             t = json.load(open(p)); {cut}t['items'].append({orphan}); json.dump(t, open(p, 'w'))\""
        );
        let fake = serve(vec![
            calls(&[("c1", &edit), ("c2", "printf done >> witness.txt")]),
            Reply::Status(400, error.to_string()),
            responses_text("recovered"),
        ]);
        let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
        assert_eq!(agent(&root).run().unwrap(), 0);
        assert_eq!(std::fs::read_to_string(tmp.path().join("work/witness.txt")).unwrap(), "done");
        let sent: Vec<Value> = fake.requests.lock().unwrap().iter().map(|r| r.body["input"].clone()).collect();
        assert_eq!(sent.len(), 3, "{rewrite}");
        assert!(sent[1].to_string().contains("invalid edit"), "{rewrite}");
        for id in ["c1", "c2"] {
            let pair = |items: &Value| -> Vec<Value> {
                items.as_array().unwrap().iter().filter(|i| i["call_id"] == id).cloned().collect()
            };
            let kinds: Vec<Value> = pair(&sent[1]).iter().map(|i| i["type"].clone()).collect();
            assert_eq!(kinds, ["function_call", "function_call_output"], "{rewrite} {id}: {}", sent[1]);
            assert_eq!(pair(&sent[2]), pair(&sent[1]), "{rewrite} {id}");
        }
        assert!(!transcript(&root).iter().any(|i| i["call_id"] == "orphan"));
        assert_eq!(meta(&root)["transcript_edits"], 1, "{rewrite}");
        assert_eq!(meta(&root)["transcript_edit_pending"], false);
    }
}

fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

fn claude(script: Vec<Reply>, extra: Value) -> (Fake, tempfile::TempDir, std::path::PathBuf) {
    let fake = serve(script);
    let mut config = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base,
        "context_window": 200000, "max_turns": 4});
    config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let (tmp, root) = session(&fake, config, "unused");
    (fake, tmp, root)
}

#[test]
fn a_reply_cut_by_the_context_window_is_neither_continued_nor_run() {
    // Upstream #1281: only the output limit can be fixed by another request.
    for stop in ["max_tokens", "model_context_window_exceeded"] {
        let full = stop != "max_tokens";
        let mut first = vec![text("unfinished")];
        if full {
            first.push(json!({"type": "tool_use", "id": "toolu_7", "name": "bash",
                "input": {"command": "touch should-not-run", "description": "Touch"}}));
        }
        let script = vec![anthropic_reply(&first, stop), anthropic_reply(&[text("continued")], "end_turn")];
        let (fake, tmp, root) = claude(script, json!({}));
        let mut a = agent(&root);
        a.start().unwrap();
        let (status, answer) = a.submit("start", vec![], true).unwrap();
        let sent = fake.requests.lock().unwrap().clone();
        if !full {
            assert_eq!((status.as_str(), answer.as_str()), ("replied", "continued"));
            assert!(sent.len() == 2 && sent[1].body["messages"].to_string().contains("unfinished"));
            continue;
        }
        assert!(!tmp.path().join("work/should-not-run").exists());
        assert!(status == "context_full" && answer.contains("200,000"), "{status}: {answer}");
        let meta = meta(&root);
        assert_eq!((sent.len(), &meta["model_calls"], &meta["tool_calls"]), (1, &json!(1), &json!(0)));
        assert!(meta["output_tokens"].as_i64().unwrap() > 0, "it is paid for");
        let kept = json!(transcript(&root)).to_string();
        assert!(kept.contains("start") && !kept.contains("unfinished"), "{kept}");
    }
}

#[test]
fn a_full_context_is_summarized_once_from_the_accepted_input() {
    let full = || anthropic_reply(&[text("discard me")], "model_context_window_exceeded");
    let summary = || anthropic_reply(&[text("summary")], "end_turn");
    let reject = json!({"error": {"type": "invalid_request_error", "message": "messages.1: invalid type"}});
    for last in ["ok", "full", "bad summary", "rejected"] {
        let script = match last {
            "ok" => vec![full(), summary(), anthropic_reply(&[text("ok")], "end_turn")],
            "full" => vec![full(), summary(), full()],
            "bad summary" => vec![full(), full()],
            _ => vec![full(), summary(), Reply::Status(400, reject.to_string())],
        };
        let n = script.len();
        let (fake, _tmp, root) = claude(script, json!({"compaction": {"enabled": false, "keep_recent_tokens": 100}}));
        let mut a: Agent = agent(&root);
        a.start().unwrap();
        a.items = vec![
            json!({"role": "user", "content": [text(&"old request ".repeat(1000))]}),
            json!({"role": "assistant", "content": [text("old answer")]}),
            json!({"role": "user", "content": [text(&"recent request ".repeat(100))]}),
        ];
        a.save_transcript(true).unwrap();
        let mut edited = a.items.clone();
        edited.push(json!({"role": "user", "content": [text("later input")]}));
        std::fs::write(root.join("transcript.json"), json!({"items": edited}).to_string()).unwrap();
        let (status, why) = a.run_turn(true).unwrap();
        let expected = match last {
            "ok" => "replied",
            "rejected" => "error",
            _ => "context_full",
        };
        assert_eq!(status, expected, "{last}: {why}");
        let sent = fake.requests.lock().unwrap().clone();
        let with_tools: Vec<bool> =
            sent.iter().map(|r| r.body["tools"].as_array().is_some_and(|t| !t.is_empty())).collect();
        assert_eq!(with_tools, [true, false, true][..n], "{last}");
        assert!(sent[1..].iter().all(|r| !r.body.to_string().contains("discard me")), "{last}");
        assert!(!json!(transcript(&root)).to_string().contains("discard me"), "{last}");
        assert_eq!(a.meta["model_calls"], if last == "rejected" { 2 } else { n }, "{last}");
        if last == "rejected" || last == "bad summary" {
            edited.push(json!({"role": "system",
                "content": "[harness] loaded your edited transcript.json (3 -> 4 items)."}));
            assert!(transcript(&root) == edited, "{last}");
            let mut resumed = agent(&root);
            assert!(resumed.start().unwrap() && resumed.items == edited && !resumed.edited_pending, "{last}");
        }
    }
}

#[test]
fn an_empty_credit_balance_in_the_stream_is_not_retried() {
    let error = json!({"message": "You have no credits remaining.", "type": "insufficient_quota",
        "code": "credit_balance_exhausted"});
    let failure = Reply::Sse(sse(&[json!({"type": "error", "error": error})]));
    let fake = serve(vec![failure, responses_text("ok")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let mut a = agent(&root);
    assert_eq!(a.run().unwrap(), 1);
    assert_eq!((fake.requests.lock().unwrap().len(), &a.meta["throttle_waits"]), (1, &json!(0)));
    let why = a.meta["finish_summary"].as_str().unwrap();
    assert!(why.contains("no credit or quota left") && !why.contains("could not be read"), "{why}");
}

#[test]
fn a_context_overflow_sent_as_a_server_error_is_not_retried_whatever_retry_after_says() {
    let body = json!({"error": {"message": "maximum context length exceeded"}}).to_string();
    let fake = serve(vec![Reply::RetryAfter(500, 1, body), responses_text("unexpected")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol", "stream_max_retries": 2}), "t");
    let mut a = agent(&root);
    a.run().unwrap();
    assert_eq!((&a.meta["status"], &a.meta["throttle_waits"]), (&json!("context_full"), &json!(0)));
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
}

/// A Chat Completions answer with *usage*.
fn chat_usage(usage: &Value) -> Reply {
    let chunk = json!({"model": "m", "choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": "stop"}],
        "usage": usage});
    Reply::Sse(sse(&[chunk]) + "data: [DONE]\n\n")
}

#[test]
fn what_a_key_of_ones_own_costs_at_openrouter_counts_toward_the_budget() {
    // Upstream #566: only the router's own fee, often zero, was counted.
    for fee in [0.0, 0.00001] {
        let usage = json!({"prompt_tokens": 10, "completion_tokens": 2, "cost": fee, "is_byok": true,
            "cost_details": {"upstream_inference_cost": 0.00007}});
        let fake = serve(vec![chat_usage(&usage), chat_usage(&usage)]);
        let config =
            json!({"provider": "openai-chat", "model": "anthropic/claude-sonnet-5.5", "max_cost_usd": 0.00006});
        let (_tmp, root) = session(&fake, config, "unused");
        let mut a = agent(&root);
        a.start().unwrap();
        assert_eq!(a.submit("first", vec![], true).unwrap().0, "replied");
        assert_eq!(a.submit("second", vec![], true).unwrap().0, "stopped_max_cost");
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
        assert_eq!(a.meta["cost_known"], true);
        assert!((a.meta["cost_usd"].as_f64().unwrap() - 0.00007 - fee).abs() < 1e-9, "{}", a.meta["cost_usd"]);
    }
}

#[test]
fn the_price_of_a_call_is_the_reported_total_or_the_list_price() {
    let claude = "anthropic/claude-sonnet-5.5";
    let list = 10.0 * 2e-6 + 2.0 * 10e-6;
    let tokens = |extra: Value| {
        let mut u = json!({"prompt_tokens": 10, "completion_tokens": 2});
        u.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        u
    };
    let upstream = |cost: Value| json!({"cost": 0, "is_byok": true, "cost_details": {"upstream_inference_cost": cost}});
    let other =
        |cost: f64| json!({"cost": cost, "is_byok": false, "cost_details": {"upstream_inference_cost": 0.00007}});
    let cases = [
        (claude, tokens(json!({"cost": 0, "is_byok": true, "cost_details": null})), None, Some(list)),
        (claude, tokens(upstream(json!("unavailable"))), None, Some(list)),
        (claude, tokens(upstream(json!(0))), None, Some(0.0)),
        (claude, tokens(other(0.0)), None, Some(0.0)),
        (claude, tokens(other(0.00005)), None, Some(0.00005)),
        (claude, tokens(upstream(json!(0.00007))), Some(json!({"output": 0.0001})), Some(0.0002)),
        ("unpriced-model", json!({"cost": 0.00001, "is_byok": true}), None, None),
    ];
    for (model, usage, pricing, cost) in cases {
        let fake = serve(vec![chat_usage(&usage)]);
        let mut config = json!({"provider": "openai-chat", "model": model});
        if let Some(p) = pricing {
            config["pricing_per_token"] = p;
        }
        let (_tmp, root) = session(&fake, config, "t");
        let mut a = agent(&root);
        assert_eq!(a.run().unwrap(), 0);
        assert_eq!(a.meta["cost_known"], cost.is_some(), "{usage}");
        let spent = a.meta["cost_usd"].as_f64().unwrap();
        assert!((spent - cost.unwrap_or(0.0)).abs() < 1e-9, "{usage}: {spent}");
    }
}
