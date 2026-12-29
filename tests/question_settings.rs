//! The preferences of a conversation: progress updates and the model's questions (upstream 4d9a82a, 42a47a6).

mod common;

use common::*;
use freehand::chat::{Chat, Notify};
use freehand::questions::Questions;
use freehand::repl::Repl;
use freehand::runtime::progress;
use freehand::session;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    let (_tmp, root) = common::session(&fake, json!({"model": "gpt-6.1-sol", TOOL: false}), "unused");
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
    let (_tmp, root) = common::session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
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

/// The settings of the home this binary uses: *extra* and nothing left from another test.
fn settings(extra: Value) {
    setup();
    let path = session::settings_path();
    std::fs::write(path, extra.to_string()).unwrap();
}

fn nothing() -> Notify {
    Arc::new(|| {})
}

fn wait(chat: &mut Chat) {
    let t0 = Instant::now();
    while chat.busy() {
        chat.poll();
        assert!(t0.elapsed() < Duration::from_secs(20), "the turn did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn new_chat(fake: &Fake) -> (tempfile::TempDir, Chat) {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    session::set_trust(&cwd, true).unwrap();
    let overrides = json!({"api_base": format!("{}/v1", fake.base), "api_key_env": KEY_ENV, "model": "gpt-6.1-sol"});
    let chat = Chat::new_with(&cwd, true, overrides.as_object().unwrap().clone());
    (work, chat)
}

/// Whether a request had the questions, and whether it had the progress updates.
fn preferences(body: &Value) -> (bool, bool) {
    (offers_questions(body), body["instructions"].as_str().unwrap().contains(progress::PROMPT))
}

#[test]
fn a_changed_preference_applies_from_the_next_turn_and_leaves_the_session_file_alone() {
    settings(json!({}));
    let fake = serve(vec![
        responses_call("c1", "sleep 1"),
        responses_text("First."),
        responses_text("Second."),
        responses_text("Third."),
    ]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("First", nothing()).unwrap();
    let t0 = Instant::now();
    while fake.requests.lock().unwrap().is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(10), "no request");
        std::thread::sleep(Duration::from_millis(10));
    }
    // changed while the command runs: the turn ends with the settings it began with
    session::save_setting(TOOL, json!(false)).unwrap();
    session::save_setting("progress_updates", json!(false)).unwrap();
    wait(&mut chat);
    let dir = chat.dir.clone().unwrap();
    let saved = std::fs::read(dir.join("config.json")).unwrap();
    chat.send("Second", nothing()).unwrap();
    wait(&mut chat);

    // opened again, with a session file that still says yes
    let mut again = Chat::open(&dir).unwrap();
    assert_eq!((&again.cfg[TOOL], &again.cfg["progress_updates"]), (&json!(false), &json!(false)));
    settings(json!({TOOL: true}));
    again.send("Third", nothing()).unwrap();
    wait(&mut again);
    let seen: Vec<(bool, bool)> = bodies(&fake).iter().map(preferences).collect();
    assert_eq!(seen, [(true, true), (true, true), (false, false), (true, true)]);
    assert_eq!(std::fs::read(dir.join("config.json")).unwrap(), saved, "the session's file is not rewritten");
}

#[test]
fn the_preferences_are_kept_while_the_settings_cannot_be_read() {
    settings(json!({"progress_updates": false}));
    let fake = serve(vec![]);
    let (_tmp, root) = common::session(&fake, json!({"model": "gpt-6.1-sol", "progress_updates": true}), "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    assert!(session::apply_conversation_settings(&mut a));
    assert!(!session::apply_conversation_settings(&mut a), "nothing is left to change");
    assert!(!a.prompt.contains(progress::PROMPT));
    std::fs::write(session::settings_path(), "{broken").unwrap();
    assert!(!session::apply_conversation_settings(&mut a));
    assert_eq!(a.cfg["progress_updates"], false);
    settings(json!({"progress_updates": "yes"}));
    assert!(!session::apply_conversation_settings(&mut a), "a value that is not a boolean changes nothing");
}

#[test]
fn an_open_terminal_reads_new_preferences_before_its_next_turn() {
    settings(json!({}));
    let fake = serve(vec![responses_text("First."), responses_text("Second.")]);
    let (_tmp, root) = common::session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    let mut repl = Repl::open(&root, root.parent().unwrap()).unwrap();
    repl.send("First");
    session::save_setting("progress_updates", json!(false)).unwrap();
    repl.send("Second");
    let seen: Vec<(bool, bool)> = bodies(&fake).iter().map(preferences).collect();
    assert_eq!(seen, [(false, true), (false, false)]);
}
