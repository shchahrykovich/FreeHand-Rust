//! A restart does not take the counter file for the proof that there is a conversation (upstream #584).

mod common;

use common::*;
use serde_json::{json, Value};
use std::path::Path;

fn said(role: &str, text: &str) -> Value {
    let kind = if role == "user" { "input_text" } else { "output_text" };
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

fn meta(root: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(root.join(".state/meta.json")).unwrap()).unwrap()
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn the_history_is_recovered_without_its_counters() {
    for counters in [None, Some("{}"), Some("[]"), Some("[1]"), Some(r#"{"turn": 2}"#)] {
        let fake = serve(vec![responses_text("continued")]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "Create hello.txt");
        let mut first = agent(&root);
        assert!(!first.start().unwrap());
        first.items = vec![said("user", "original question"), said("assistant", "prior work")];
        first.save_transcript(true).unwrap();
        if let Some(text) = counters {
            write(&root.join(".state/meta.json"), text);
        }
        assert_eq!(agent(&root).run().unwrap(), 0);
        assert_eq!(transcript(&root)[..2], first.items, "{counters:?}");
        let sent = fake.requests.lock().unwrap()[0].body["input"].to_string();
        assert!(sent.contains("prior work") && !sent.contains("Create hello.txt"), "{counters:?}");
        assert_eq!(meta(&root)["cost_known"], false, "{counters:?}");
    }
}

#[test]
fn an_edited_list_is_accepted_and_an_invalid_history_is_never_overwritten() {
    for wrapped in [true, false] {
        let fake = serve(vec![]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
        let file = |items: Value| if wrapped { json!({"items": items}) } else { items }.to_string();
        let path = root.join("transcript.json");
        let items = vec![said("assistant", "kept")];
        write(&path, &file(json!(items)));
        let mut a = agent(&root);
        assert!(a.start().unwrap());
        assert_eq!(a.items, items);
        let invalid = file(json!([1]));
        write(&path, &invalid);
        assert_eq!(freehand::runtime::agent::run_session(&root, false), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        assert!(fake.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn the_last_good_copy_is_used_when_the_counters_are_missing_too() {
    let fake = serve(vec![]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let mut original = agent(&root);
    original.items = vec![said("assistant", "last accepted")];
    original.save_transcript(true).unwrap();
    write(&root.join("transcript.json"), "{");
    let mut resumed = agent(&root);
    assert!(resumed.start().unwrap());
    assert_eq!(resumed.items, original.items);
    assert_eq!(resumed.meta["cost_known"], false);
}

#[test]
fn the_output_of_earlier_commands_is_kept() {
    for journal in [true, false] {
        let fake = serve(vec![
            responses_call("c1", "printf previous"),
            responses_text("first reply"),
            responses_call("c2", "printf next"),
            responses_text("second reply"),
        ]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
        assert_eq!(agent(&root).run().unwrap(), 0);
        let outputs = root.join("log/outputs");
        let saved = std::fs::read(outputs.join("t001_c1.txt")).unwrap();
        let before = transcript(&root);
        std::fs::remove_file(root.join(".state/meta.json")).unwrap();
        let path = root.join("log/journal.jsonl");
        if journal {
            // the last record was cut off by a crash
            let text = std::fs::read_to_string(&path).unwrap();
            write(&path, &(text + "{\"turn\":"));
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        assert_eq!(agent(&root).run().unwrap(), 0);
        assert_eq!(transcript(&root)[..before.len()], before);
        assert_eq!(std::fs::read(outputs.join("t001_c1.txt")).unwrap(), saved);
        // without the journal only the output file tells how far the session was
        let next = outputs.join(if journal { "t003_c1.txt" } else { "t002_c1.txt" });
        assert!(std::fs::read_to_string(next).unwrap().contains("next"));
        assert_eq!(meta(&root)["cost_known"], false);
    }
}

#[test]
fn a_budget_stops_a_recovered_history_before_it_spends() {
    let fake = serve(vec![responses_text("unexpected")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol", "max_cost_usd": 1}), "t");
    let items = vec![said("assistant", "previous answer")];
    write(&root.join("transcript.json"), &json!({"items": items}).to_string());
    assert_eq!(agent(&root).run().unwrap(), 0);
    assert_eq!(meta(&root)["status"], "stopped_max_cost");
    assert_eq!(transcript(&root), items);
    assert!(fake.requests.lock().unwrap().is_empty());
}

/// Upstream #1034: the second edit was measured against the last save, so an item of the first was sent twice, or an
/// unsaved one was lost.
#[test]
fn a_second_edit_before_a_save_does_not_repeat_or_drop_items() {
    for skip in [1, 0] {
        let fake = serve(vec![]);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
        let path = root.join("transcript.json");
        let mut a = agent(&root);
        a.items = vec![said("user", "u1"), said("assistant", "a1")];
        a.save_transcript(true).unwrap();
        let mut grown = a.items.clone();
        grown.extend([said("user", "u2"), said("assistant", "a2")]);
        write(&path, &json!({"items": grown}).to_string());
        a.load_transcript_if_edited("before the call");
        a.items.push(said("user", "u3")); // output of the current turn, not saved yet
        let again = &grown[skip..];
        write(&path, &format!("{:#}", json!({"items": again})));
        a.load_transcript_if_edited("mid-turn");
        assert_eq!(a.items, [again, &[said("user", "u3")]].concat(), "{skip}");
    }
}

#[test]
fn a_second_edit_after_shortening_the_history_keeps_the_unsaved_call_and_its_result() {
    let fake = serve(vec![]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    let path = root.join("transcript.json");
    let mut a = agent(&root);
    a.items = vec![said("user", "question"), said("assistant", "old answer")];
    a.save_transcript(true).unwrap();
    let first = json!({"items": [said("user", "question")]}).to_string();
    write(&path, &first);
    a.load_transcript_if_edited("before the call");
    let call = json!({"type": "function_call", "name": "bash", "call_id": "c1", "arguments": "{}"});
    let result = json!({"type": "function_call_output", "call_id": "c1", "output": "done"});
    a.items.extend([call.clone(), result.clone()]);
    let edited = said("user", "revised question");
    write(&path, &json!({"items": [edited]}).to_string());
    a.load_transcript_if_edited("mid-turn");
    assert_eq!(a.items, [edited, call, result]);
    // the journal compares the second edit with the first, not with the last save
    let journal = std::fs::read_to_string(root.join("log/journal.jsonl")).unwrap();
    let last: Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!((&last["items_before"], &last["bytes_before"]), (&json!(1), &json!(first.len())));
}
