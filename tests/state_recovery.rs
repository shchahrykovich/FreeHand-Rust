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

const ORPHAN: &str = "No tool call found for function call output with call_id orphan.";

fn orphan() -> Value {
    json!({"type": "function_call_output", "call_id": "orphan", "output": "invalid edit"})
}

fn rejected() -> Reply {
    Reply::Status(400, json!({"error": {"code": "validation_error", "message": ORPHAN}}).to_string())
}

/// What the person said, in a request or in transcript.json.
fn from_user(items: &Value) -> Vec<Value> {
    let items = items.as_array().unwrap();
    items.iter().filter(|i| i["role"] == "user").map(|i| i["content"].clone()).collect()
}

/// Upstream #966: the restored copy is older than the message that was just written, which was lost with the edit.
#[test]
fn a_rejected_edit_keeps_the_new_messages_and_their_attachments() {
    let png = unb64(PNG_B64);
    let image = freehand::runtime::images::image_part(&png).unwrap();
    let mut snapshot = image.clone();
    snapshot["image_url"] = json!(format!("freehand-image:{}", freehand::util::sha_hex(&png)));
    let text = |t: &str| json!({"type": "input_text", "text": t});
    for resume in [false, true] {
        let failed = Reply::Status(401, json!({"error": {"message": "Authentication failed"}}).to_string());
        let mut replies = vec![responses_text("ok")];
        replies.extend(resume.then_some(failed));
        replies.extend([rejected(), responses_text("ok")]);
        let fake = serve(replies);
        let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
        let mut a = agent(&root);
        a.start().unwrap();
        assert_eq!(a.submit("first", vec![], true).unwrap().0, "replied");
        let mut items = transcript(&root);
        items.push(orphan());
        write(&root.join("transcript.json"), &json!({"items": items}).to_string());
        if resume {
            a.shared.queue_message("queued", vec![image.clone()]);
            assert_eq!(a.submit("next", vec![image.clone()], true).unwrap().0, "error");
            let sent = fake.requests.lock().unwrap()[1].body["input"].clone();
            assert_eq!(from_user(&sent).last().unwrap(), &json!([text("queued"), image]));
            let saved = meta(&root);
            assert!(!saved.to_string().contains("data:image/"));
            let tail = from_user(&saved["transcript_edit_tail"]);
            assert_eq!(tail, [json!([text("next"), snapshot]), json!([text("queued"), snapshot])]);
            let mut b = agent(&root);
            b.start().unwrap();
            b.add_user_context("context before restart").unwrap();
            a = agent(&root);
            a.start().unwrap();
            assert_eq!(a.submit("again", vec![], true).unwrap(), ("replied".into(), "ok".into()));
        } else {
            assert_eq!(a.submit("next", vec![image.clone()], true).unwrap(), ("replied".into(), "ok".into()));
        }
        let mut expected = vec![json!([text("first")]), json!([text("next"), image])];
        if resume {
            expected.push(json!([text("queued"), image]));
            expected.extend(["context before restart", "again"].map(|t| json!([text(t)])));
        }
        let sent: Vec<Value> = fake.requests.lock().unwrap().iter().map(|r| r.body["input"].clone()).collect();
        assert_eq!(sent.len(), if resume { 4 } else { 3 });
        let [refused, accepted] = &sent[sent.len() - 2..] else { unreachable!() };
        assert!(refused.as_array().unwrap().contains(&orphan()) && !accepted.as_array().unwrap().contains(&orphan()));
        assert_eq!((from_user(refused), from_user(accepted)), (expected.clone(), expected.clone()), "{resume}");
        let kept = json!(transcript(&root));
        let stored = json!(expected).to_string().replace(&image.to_string(), &snapshot.to_string());
        assert_eq!(json!(from_user(&kept)).to_string(), stored);
        assert!(!kept.as_array().unwrap().contains(&orphan()));
        // accepted: nothing is left to put back
        assert!(meta(&root).get("transcript_edit_tail").is_none());
        assert_eq!(meta(&root)["transcript_edit_pending"], false);
    }
}

#[test]
fn a_rejected_edit_keeps_the_command_that_made_it_and_its_result() {
    let edit = "python3 -c \"import json, os; p = os.environ['FREEHAND_SESSION'] + '/transcript.json'; \
        t = json.load(open(p)); t['items'].append({'type': 'function_call_output', 'call_id': 'orphan', \
        'output': 'invalid edit'}); json.dump(t, open(p, 'w'))\"";
    let fake = serve(vec![responses_call("c1", edit), rejected(), responses_text("done")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "t");
    assert_eq!(agent(&root).run().unwrap(), 0);
    let sent: Vec<Value> = fake.requests.lock().unwrap().iter().map(|r| r.body["input"].clone()).collect();
    assert_eq!(sent.len(), 3);
    let pair = |items: &Value| -> Vec<Value> {
        items.as_array().unwrap().iter().filter(|i| i["call_id"] == "c1").cloned().collect()
    };
    let completed = pair(&sent[1]);
    let kinds: Vec<&Value> = completed.iter().map(|i| &i["type"]).collect();
    assert_eq!(kinds, ["function_call", "function_call_output"]);
    assert_eq!(pair(&sent[2]), completed);
    assert!(sent[2].to_string().contains("last accepted transcript was restored"));
    assert!(!transcript(&root).contains(&orphan()));
}

/// A session with one finished turn, after which *item* was added to transcript.json while nothing ran.
fn edited_offline(fake: &Fake, item: Value) -> (tempfile::TempDir, std::path::PathBuf) {
    let (tmp, root) = session(fake, json!({"model": "gpt-6.1-sol", "max_turns": 4}), "unused");
    let mut first = agent(&root);
    first.start().unwrap();
    assert_eq!(first.submit("first", vec![], true).unwrap(), ("replied".into(), "ok".into()));
    let mut items = transcript(&root);
    items.push(item);
    write(&root.join("transcript.json"), &json!({"items": items}).to_string());
    (tmp, root)
}

fn last_good(root: &Path) -> String {
    std::fs::read_to_string(root.join(".state/transcript.last_good.json")).unwrap()
}

fn count(root: &Path, kind: &str) -> usize {
    journal_kinds(root).iter().filter(|k| *k == kind).count()
}

#[test]
fn an_edit_made_while_nothing_ran_is_taken_back_when_the_api_rejects_it() {
    // Upstream #623: it was loaded as if the API had accepted it, so there was nothing to go back to.
    let error = json!({"code": "validation_error",
        "message": "No tool call found for function call output with call_id orphan."});
    let fake = serve(vec![
        responses_text("ok"),
        Reply::Status(400, json!({"error": error}).to_string()),
        responses_text("ok"),
    ]);
    let orphan = json!({"type": "function_call_output", "call_id": "orphan", "output": "invalid"});
    let (_tmp, root) = edited_offline(&fake, orphan);
    let mut resumed = agent(&root);
    resumed.start().unwrap();
    assert_eq!(resumed.submit("after offline edit", vec![], true).unwrap(), ("replied".into(), "ok".into()));
    let sent: Vec<String> = fake.requests.lock().unwrap().iter().map(|r| r.body["input"].to_string()).collect();
    assert_eq!(sent.len(), 3);
    assert!(sent[1].contains("orphan") && !sent[2].contains("\"orphan\""), "{}", sent[2]);
    assert!(sent[2].contains("last accepted transcript was restored") && sent[2].contains("after offline edit"));
    assert!(!last_good(&root).contains("\"orphan\"") && !json!(transcript(&root)).to_string().contains("\"orphan\""));
    let meta = meta(&root);
    assert_eq!((&meta["transcript_edits"], &meta["transcript_edit_pending"]), (&json!(1), &json!(false)));
    assert_eq!((count(&root, "transcript_edit"), count(&root, "transcript_revert")), (1, 1));
}

#[test]
fn a_command_of_the_person_before_a_restart_is_not_an_edit() {
    let fake = serve(vec![responses_text("ok"), responses_text("after")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol", "max_turns": 4}), "unused");
    let mut first = agent(&root);
    first.start().unwrap();
    first.submit("first", vec![], true).unwrap();
    first.add_user_context("I ran this command myself:\n$ true").unwrap();
    let mut resumed = agent(&root);
    resumed.start().unwrap();
    assert_eq!(resumed.submit("second", vec![], true).unwrap(), ("replied".into(), "after".into()));
    assert!(fake.requests.lock().unwrap()[1].body["input"].to_string().contains("$ true"));
    assert_eq!((meta(&root)["transcript_edits"].as_i64().unwrap_or(0), count(&root, "transcript_edit")), (0, 0));
}

#[test]
fn an_edit_made_while_nothing_ran_counts_once_the_api_accepts_it() {
    let fake = serve(vec![responses_text("ok"), responses_text("after")]);
    let (_tmp, root) = edited_offline(&fake, said("user", "offline"));
    let mut resumed = agent(&root);
    resumed.start().unwrap();
    assert!(!json!(resumed.items).to_string().contains("offline"), "not before the next message");
    assert_eq!(resumed.submit("second", vec![], true).unwrap(), ("replied".into(), "after".into()));
    assert!(fake.requests.lock().unwrap()[1].body["input"].to_string().contains("offline"));
    assert!(last_good(&root).contains("offline"));
    let meta = meta(&root);
    assert_eq!((&meta["transcript_edits"], &meta["transcript_edit_pending"]), (&json!(1), &json!(false)));
    assert_eq!(count(&root, "transcript_edit"), 1);
}
