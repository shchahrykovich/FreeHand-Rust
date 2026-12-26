//! The native reasoning mode `persistent` (upstream #933) against a fake server: no real API and no real clock.

mod common;

use common::*;
use freehand::runtime::agent::{Agent, TurnError};
use freehand::session;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const MODEL: &str = "gpt-6.3-astra";

fn deadline(id: &str, at: &str) -> Value {
    json!({"type": "reasoning_deadline", "id": id, "deadline": at, "reason": "activated"})
}

fn first_deadline() -> Value {
    deadline("rd_1", "2026-12-08T14:00:00Z")
}

fn timing() -> Vec<Value> {
    vec![
        first_deadline(),
        json!({"type": "current_time_reminder", "id": "ctr_1", "current_time": "2026-12-07T14:00:00Z"}),
        json!({"type": "clock_call", "id": "cc_1", "call_id": "clock_1"}),
        json!({"type": "clock_call_output", "id": "cco_1", "call_id": "clock_1", "output": "2026-12-07T14:20:00Z"}),
    ]
}

fn reasoning(id: &str) -> Value {
    json!({"type": "reasoning", "id": id, "summary": [], "encrypted_content": format!("enc-{id}")})
}

fn say(text: &str, phase: &str) -> Value {
    json!({"type": "message", "id": "m", "role": "assistant", "phase": phase,
        "content": [{"type": "output_text", "text": text}]})
}

fn bash(id: &str, command: &str) -> Value {
    json!({"type": "function_call", "id": "fc", "call_id": id, "name": "bash",
        "arguments": json!({"command": command, "description": "Run"}).to_string()})
}

fn reply_with(items: &[Value], fields: Value) -> Reply {
    let mut events: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, item)| json!({"type": "response.output_item.done", "output_index": i, "item": item}))
        .collect();
    let mut response = json!({"status": "completed", "model": MODEL, "usage": usage()});
    response.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let kind = format!("response.{}", response["status"].as_str().unwrap());
    events.push(json!({"type": kind, "response": response}));
    Reply::Sse(sse(&events))
}

fn reply(items: &[Value]) -> Reply {
    reply_with(items, json!({}))
}

/// A session in the mode, and an agent that takes the fake server for OpenAI's own address.
fn native(fake: &Fake, mut config: Value) -> (tempfile::TempDir, PathBuf) {
    config["model"] = json!(MODEL);
    let (tmp, root) = session(fake, config, "begin");
    let path = root.join("config.json");
    let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    saved["reasoning_effort"] = json!("persistent");
    std::fs::write(path, saved.to_string()).unwrap();
    (tmp, root)
}

fn open(fake: &Fake, root: &Path) -> Agent {
    let mut a = agent(root);
    a.persistent_base = format!("{}/v1", fake.base);
    a
}

fn started(fake: &Fake, root: &Path) -> Agent {
    let mut a = open(fake, root);
    a.start().unwrap();
    a
}

fn ask(a: &mut Agent, text: &str) -> (String, String) {
    match a.submit(text, vec![], true) {
        Ok(r) => r,
        Err(TurnError::Cancelled) => panic!("cancelled"),
        Err(e) => panic!("{e}"),
    }
}

fn bodies(fake: &Fake) -> Vec<Value> {
    fake.requests.lock().unwrap().iter().map(|r| r.body.clone()).collect()
}

fn input(body: &Value) -> &Vec<Value> {
    body["input"].as_array().unwrap()
}

fn count(items: &[Value], wanted: &Value) -> usize {
    items.iter().filter(|i| *i == wanted).count()
}

#[test]
fn the_clock_and_its_deadline_are_replayed_after_a_command() {
    let mut first = vec![reasoning("rs_1")];
    first.extend(timing());
    first.extend([say("Checking", "commentary"), bash("c1", "echo done")]);
    let fake =
        serve(vec![reply(&first), reply(&[bash("c2", "echo again")]), reply(&[say("Finished", "final_answer")])]);
    let (_tmp, root) = native(&fake, json!({"reasoning_summary": "auto"}));
    let mut a = started(&fake, &root);
    assert_eq!(ask(&mut a, "Verify"), ("replied".into(), "Finished".into()));
    let bodies = bodies(&fake);
    assert_eq!((bodies.len(), a.meta["tool_calls"].as_i64()), (3, Some(2)));
    for body in &bodies {
        let mode = json!({"experimental": {"persistent": {"deadline": "24h"}}, "summary": "auto"});
        assert_eq!(body["reasoning"], mode);
        let tools = body["tools"].as_array().unwrap();
        assert_eq!((tools.len(), tools.last()), (2, Some(&json!({"type": "clock"}))));
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    }
    for body in &bodies[1..] {
        let items = input(body);
        let at = items.iter().position(|i| *i == first_deadline()).unwrap();
        assert_eq!(items[at..at + 4], timing()[..], "the timing items go back whole and in order");
        assert_eq!(items[at - 1]["encrypted_content"], "enc-rs_1");
        assert_eq!(items[at + 4]["phase"], "commentary");
        assert_eq!((&items[at + 5]["call_id"], &items[at + 6]["call_id"]), (&json!("c1"), &json!("c1")));
    }
}

#[test]
fn a_resumed_run_keeps_its_deadline_and_a_fixed_effort_sends_no_timing() {
    let fake = serve(vec![
        reply(&[first_deadline(), bash("c1", "echo ok")]),
        reply(&[say("done", "final_answer")]),
        reply(&[say("normal", "final_answer")]),
    ]);
    let (_tmp, root) = native(&fake, json!({"max_turns": 1}));
    assert_eq!(open(&fake, &root).run().unwrap(), 0);
    assert_eq!(open(&fake, &root).run().unwrap(), 0);
    let mut a = started(&fake, &root);
    a.cfg.insert("reasoning_effort".into(), json!("high"));
    assert_eq!(ask(&mut a, "next"), ("replied".into(), "normal".into()));
    let bodies = bodies(&fake);
    assert_eq!(count(input(&bodies[1]), &first_deadline()), 1);
    assert_eq!(count(input(&bodies[2]), &first_deadline()), 0);
    assert_eq!(bodies[2]["reasoning"], json!({"effort": "high"}));
    assert_eq!(bodies[2]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(count(&transcript(&root), &first_deadline()), 1, "the transcript keeps it");
}

#[test]
fn a_run_stops_when_an_edit_removes_the_deadline() {
    let empty = r#"echo '{"items": []}' > ../session/transcript.json"#; // the workdir is beside the session
    let fake = serve(vec![
        reply(&[first_deadline(), bash("c1", "true")]),
        reply(&[bash("c2", empty)]),
        reply(&[say("no", "final_answer")]),
    ]);
    let (_tmp, root) = native(&fake, json!({}));
    let mut a = open(&fake, &root);
    assert_eq!(a.run().unwrap(), 1);
    let summary = a.meta["finish_summary"].as_str().unwrap();
    assert!(summary.contains("changed the Persistent deadline"), "{summary}");
    assert_eq!(bodies(&fake).len(), 2);
}

#[test]
fn an_expired_a_refused_and_a_missing_deadline_end_the_turn_without_a_retry_or_a_command() {
    let refused = |code: &str| {
        let error = json!({"error": {"code": code, "message": "reasoning.persistent"}});
        Reply::Status(400, error.to_string())
    };
    let failed = json!({"type": "response.failed", "response": {"status": "failed",
        "error": {"code": "reasoning_deadline_exceeded", "message": "Deadline exceeded"}}});
    let cut = json!({"status": "incomplete", "incomplete_details": {"reason": "reasoning_deadline_exceeded"}});
    let cases = [
        (refused("reasoning_deadline_exceeded"), "expired"),
        (Reply::Sse(sse(&[failed])), "expired"),
        (reply_with(&[first_deadline(), say("partial", "commentary")], cut), "expired"),
        (refused("invalid_request_error"), "Persistent reasoning was rejected"),
        (reply(&[bash("c1", "echo no")]), "No Persistent deadline returned"),
    ];
    for (answer, wanted) in cases {
        let fake = serve(vec![answer, reply(&[say("must not be asked", "final_answer")])]);
        let (_tmp, root) = native(&fake, json!({}));
        let mut a = started(&fake, &root);
        let (status, text) = ask(&mut a, "begin");
        assert!(status == "error" && text.contains(wanted), "{wanted}: {status} {text}");
        assert_eq!((bodies(&fake).len(), a.meta["tool_calls"].as_i64()), (1, Some(0)), "{wanted}");
    }
}

#[test]
fn a_summary_starts_no_clock_and_keeps_the_deadline() {
    let fake = serve(vec![reply(&[say("checkpoint", "final_answer")]), reply(&[say("done", "final_answer")])]);
    let compaction = json!({"enabled": true, "threshold_tokens": 2000, "keep_recent_tokens": 200});
    let (_tmp, root) = native(&fake, json!({"compaction": compaction}));
    let mut a = started(&fake, &root);
    let user = |text: String| {
        json!({"type": "message", "role": "user", "content": [{"type": "input_text",
        "text": text}]})
    };
    a.items = vec![user("old request ".repeat(1000)), first_deadline(), say("old work", "final_answer")];
    a.items.push(user("recent request ".repeat(100)));
    a.save_transcript(true).unwrap();
    assert_eq!(a.run_turn(false).unwrap(), ("done".into(), "done".into()));
    let bodies = bodies(&fake);
    assert_eq!((&bodies[0]["tools"], bodies[0].get("reasoning")), (&json!([]), None));
    assert_eq!(input(&bodies[1])[1], first_deadline());
    assert_eq!(count(input(&bodies[1]), &first_deadline()), 1);
    assert_eq!(bodies[1]["tools"].as_array().unwrap().last(), Some(&json!({"type": "clock"})));
}

#[test]
fn an_unsupported_address_or_credential_never_gets_a_request() {
    let fake = serve(vec![]);
    let (_tmp, root) = native(&fake, json!({}));
    let mut a = agent(&root); // the fake server is not OpenAI's own address
    a.start().unwrap();
    let (status, text) = ask(&mut a, "start");
    assert!(status == "error" && text.contains("Persistent requires"), "{text}");
    let mut a = started(&fake, &root);
    a.cfg.insert("api_key_env".into(), json!("FH_TEST_NO_SUCH_KEY"));
    let (status, text) = ask(&mut a, "start");
    assert!(status == "error" && text.contains("Persistent requires"), "{text}");
    assert!(bodies(&fake).is_empty());
}

#[test]
fn a_new_task_takes_the_new_deadline_of_the_service() {
    let second = deadline("rd_2", "2026-12-09T14:00:00Z");
    let fake = serve(vec![
        reply(&[first_deadline(), say("One", "final_answer")]),
        reply(&[second.clone(), bash("c1", "echo ok")]),
        reply(&[say("Two", "final_answer")]),
    ]);
    let (_tmp, root) = native(&fake, json!({}));
    let mut a = started(&fake, &root);
    assert_eq!(ask(&mut a, "First").1, "One");
    assert_eq!(ask(&mut a, "Second").1, "Two");
    let bodies = bodies(&fake);
    let deadlines: Vec<&Value> = input(&bodies[2]).iter().filter(|i| i["type"] == "reasoning_deadline").collect();
    assert_eq!(deadlines, [&first_deadline(), &second]);
}

#[test]
fn an_empty_reply_keeps_its_reasoning_when_the_api_reports_removed_input() {
    let removed = json!({"input_transformations": [{"type": "reasoning", "action": "removed", "id": "rs0"}]});
    let fake =
        serve(vec![reply_with(&[reasoning("rs0"), first_deadline()], removed), reply(&[say("Done", "final_answer")])]);
    let (_tmp, root) = native(&fake, json!({}));
    let mut a = started(&fake, &root);
    assert_eq!(ask(&mut a, "Verify"), ("replied".into(), "Done".into()));
    let bodies = bodies(&fake);
    let kept: Vec<&Value> = input(&bodies[1]).iter().filter(|i| i["type"] == "reasoning").collect();
    assert_eq!((kept.len(), &kept[0]["encrypted_content"]), (1, &json!("enc-rs0")));
    assert_eq!(count(input(&bodies[1]), &first_deadline()), 1);
}

#[test]
fn persistent_is_offered_only_on_a_native_connection_and_a_model_switch_leaves_it() {
    setup();
    let object = |v: Value| v.as_object().unwrap().clone();
    let offers = |changes: Value| {
        let mut cfg = object(json!({"model": MODEL, "provider": "openai-responses", "auth": "api_key"}));
        cfg.extend(object(changes));
        session::model_efforts(&cfg).contains(&"persistent")
    };
    assert!(offers(json!({})) && offers(json!({"api_base": "https://api.openai.com/v1/", "gateway": null})));
    for other in [
        json!({"auth": "chatgpt"}),
        json!({"provider": "openai-chat"}),
        json!({"api_base": "https://gateway.example/v1"}),
        json!({"gateway": {"api_base": "https://api.openai.com/v1"}}),
        json!({"model": "gpt-6.2-astra"}),
    ] {
        assert!(!offers(other.clone()), "{other}");
    }
    let cfg = object(json!({"model": MODEL, "auth": "chatgpt", "reasoning_effort": "persistent"}));
    let effort = |model: &str| session::model_changes(&cfg, model).get("reasoning_effort").cloned();
    assert_eq!(effort(MODEL), None, "the same configuration is not silently changed");
    assert_eq!(effort("gpt-6.2-astra"), Some(json!("high")));
}
