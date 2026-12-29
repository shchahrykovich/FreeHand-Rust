//! The preferences of a conversation: progress updates and the model's questions (upstream 4d9a82a, 42a47a6).

mod common;

use common::*;
use freehand::questions::Questions;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

const TOOL: &str = "request_user_input";

/// A reply in which the model asks the person, without waiting for the answer.
fn ask() -> Reply {
    let args = json!({"questions": [{"title": "Export format?"}]}).to_string();
    Reply::Sse(sse(&[
        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "function_call", "id": "fc",
            "call_id": "ask_1", "name": TOOL, "arguments": args}}),
        json!({"type": "response.completed", "response": {"status": "completed", "usage": usage()}}),
    ]))
}

fn offers_questions(body: &Value) -> bool {
    let named = body["tools"].as_array().unwrap().iter().any(|t| t["name"] == TOOL);
    assert_eq!(body["instructions"].as_str().unwrap().contains(TOOL), named, "the prompt and the tools agree");
    named
}

fn bodies(fake: &Fake) -> Vec<Value> {
    fake.requests.lock().unwrap().iter().map(|r| r.body.clone()).collect()
}

fn set_config(root: &Path, key: &str, value: Value) {
    let path = root.join("config.json");
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config[key] = value;
    std::fs::write(path, config.to_string()).unwrap();
}

#[test]
fn disabled_questions_are_neither_advertised_nor_executed() {
    let fake = serve(vec![ask(), responses_text("Done.")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol", TOOL: false}), "unused");
    std::fs::write(root.join("prompt.md"), "Tool: bash.\n").unwrap();
    let questions = Arc::new(Questions::default());
    let mut a = agent(&root);
    a.user_input = Some(questions.clone());
    a.start().unwrap();
    assert_eq!(a.submit("Add export", vec![], true).unwrap().0, "replied");
    let sent = bodies(&fake);
    assert!(!offers_questions(&sent[0]), "{}", sent[0]);
    assert!(sent[1]["input"].to_string().contains("unknown tool request_user_input"), "{}", sent[1]);
    assert!(questions.pending().is_empty());
}

#[test]
fn a_question_setting_that_is_not_a_boolean_is_refused_with_a_note() {
    let fake = serve(vec![]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut a = agent(&root);
    a.user_input = Some(Arc::new(Questions::default()));
    for key in ["progress_updates", TOOL] {
        set_config(&root, key, json!("no"));
        a.notes.clear();
        a.load_config();
        assert!(a.notes[0].contains(&format!("({key} must be true or false)")), "{:?}", a.notes);
        set_config(&root, key, json!(true));
    }
    assert!(a.tools().iter().any(|t| t["name"] == TOOL), "on unless it is turned off");
}
