//! The conversation the window shows (freehand::chat), driven against a fake model server on 127.0.0.1: a turn in a
//! worker thread, a message queued while the model works, Stop, and the same conversation read back from the files.

mod common;

use common::*;
use freehand::chat::Chat;
use freehand::conversation::{Entry, Step};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn overrides(fake: &Fake) -> Map<String, Value> {
    let v = json!({"api_base": format!("{}/v1", fake.base), "api_key_env": KEY_ENV, "model": "gpt-6.1-sol",
                   "reasoning_effort": "low"});
    v.as_object().unwrap().clone()
}

fn new_chat(fake: &Fake) -> (tempfile::TempDir, Chat) {
    setup();
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    freehand::session::set_trust(&cwd, true).unwrap();
    let chat = Chat::new_with(&cwd, true, overrides(fake));
    (work, chat)
}

fn wait(chat: &mut Chat) {
    let t0 = Instant::now();
    while chat.busy() {
        chat.poll();
        assert!(t0.elapsed() < Duration::from_secs(20), "the turn did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
    chat.poll();
}

fn nothing() -> freehand::chat::Notify {
    Arc::new(|| {})
}

/// The conversation without the times of each work block, which differ between the live turn and its journal.
fn untimed(entries: &[Entry]) -> Vec<Entry> {
    entries
        .iter()
        .map(|e| match e {
            Entry::Work(w) => {
                let mut w = w.clone();
                w.started = 0.0;
                w.ended = Some(0.0);
                Entry::Work(w)
            }
            other => other.clone(),
        })
        .collect()
}

#[test]
fn a_message_runs_a_turn_and_the_session_is_created() {
    let fake = serve(vec![responses_call("c1", "echo hi"), responses_text("All done.")]);
    let (_work, mut chat) = new_chat(&fake);
    assert!(chat.dir.is_none(), "no session before the first message");
    chat.send("say hi", nothing()).unwrap();
    assert!(chat.busy());
    wait(&mut chat);

    let dir = chat.dir.clone().expect("the first message created the session");
    assert!(dir.join("messages.json").is_file());
    assert_eq!(chat.title, "say hi");
    assert!(chat.status.starts_with("gpt-6.1-sol · low · context 1.0K"), "{}", chat.status);
    let e = &chat.conv.entries;
    assert_eq!(e[0], Entry::User { text: "say hi".into(), queued: false, shared: false });
    let Entry::Work(w) = &e[1] else { panic!("{e:?}") };
    assert!(matches!(&w.steps[0], Step::Command { command, output, status: Some(st), .. }
        if command == "echo hi" && output == "hi" && st.starts_with("exit 0")));
    assert_eq!(e[2], Entry::Reply("All done.".into()));
    assert_eq!(e.len(), 3);

    let reqs = fake.requests.lock().unwrap().clone();
    let first = reqs[0].body["input"][0]["content"][0]["text"].as_str().unwrap();
    assert!(first.starts_with("<context>") && first.ends_with("say hi"), "the first message carries the context");

    // the same conversation, read back from the session's files
    let again = Chat::open(&dir).unwrap();
    assert_eq!(untimed(&again.conv.entries), untimed(e));
    assert_eq!(again.title, "say hi");
    assert_eq!(again.model(), "gpt-6.1-sol");
}

#[test]
fn a_message_sent_while_the_model_works_is_delivered_to_it() {
    let fake = serve(vec![responses_call("c1", "sleep 1"), responses_text("Saw both.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("start", nothing()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    chat.poll();
    chat.send("also this", nothing()).unwrap();
    assert_eq!(chat.queued, vec!["also this".to_string()]);
    wait(&mut chat);

    assert!(chat.queued.is_empty());
    let e = &chat.conv.entries;
    assert!(e.contains(&Entry::User { text: "also this".into(), queued: true, shared: false }), "{e:?}");
    assert_eq!(e.last(), Some(&Entry::Reply("Saw both.".into())));
    let reqs = fake.requests.lock().unwrap().clone();
    let second = reqs[1].body["input"].to_string();
    assert!(second.contains("also this"), "the queued message went to the model");
}

#[test]
fn stop_ends_the_turn_and_the_conversation_goes_on() {
    let fake = serve(vec![responses_call("c1", "sleep 30"), responses_text("Fine.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("wait long", nothing()).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let t0 = Instant::now();
    chat.stop();
    wait(&mut chat);
    assert!(t0.elapsed() < Duration::from_secs(10), "the command was killed");
    let e = &chat.conv.entries;
    let Entry::Work(w) = &e[1] else { panic!("{e:?}") };
    assert!(matches!(&w.steps[0], Step::Command { status: Some(s), .. } if s == "stopped" || s.contains("exit")));
    assert!(matches!(e.last(), Some(Entry::Note { text, error: false }) if text.starts_with("Interrupted")));

    chat.send("never mind", nothing()).unwrap();
    wait(&mut chat);
    assert_eq!(chat.conv.entries.last(), Some(&Entry::Reply("Fine.".into())));
}

#[test]
fn model_and_effort_chosen_before_the_first_message_are_used() {
    let fake = serve(vec![responses_text("ok")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.set_model("gpt-6.1-terra").unwrap();
    chat.set_effort("high").unwrap();
    assert_eq!((chat.model(), chat.effort()), ("gpt-6.1-terra".into(), "high".into()));
    assert!(chat.set_effort("extreme").is_err());
    chat.send("go", nothing()).unwrap();
    wait(&mut chat);
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].body["model"], "gpt-6.1-terra");
    assert_eq!(reqs[0].body["reasoning"]["effort"], "high");
    chat.set_effort("medium").unwrap();
    assert_eq!(chat.effort(), "medium", "an open session changes too");
}

#[test]
fn a_conversation_in_no_folder_gets_a_workspace_of_its_own() {
    let fake = serve(vec![responses_text("Done.")]);
    setup();
    let mut chat = Chat::new_loose(overrides(&fake));
    chat.send("hello", nothing()).unwrap();
    wait(&mut chat);
    let dir = chat.dir.clone().expect("the first message created the session");
    let info: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(info["project"], Value::Null, "{info}");
    let workspace = freehand::runtime::auth::home().join("workspaces").join(dir.file_name().unwrap());
    assert_eq!(info["cwd"].as_str().unwrap(), workspace.canonicalize().unwrap().to_string_lossy());
    assert_eq!(chat.cwd, workspace.canonicalize().unwrap());
    assert_eq!(info["interactive"], json!(true));
}

const PING: &str = ": keep-alive\n\n";

/// A reply that takes a moment and then ends as this event stream.
fn late(events: &[Value]) -> Reply {
    Reply::Slow { parts: vec![PING.into(), PING.into(), PING.into(), PING.into(), sse(events)], beat: PING }
}

fn failure() -> Value {
    json!({"type": "error", "error": {"type": "invalid_request_error", "code": "invalid_prompt", "message": "no"}})
}

/// Wait until the server has this many requests.
fn requested(fake: &Fake, n: usize) {
    let t0 = Instant::now();
    while fake.requests.lock().unwrap().len() < n {
        assert!(t0.elapsed() < Duration::from_secs(10), "no request {n}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_failed_turn_gives_back_the_messages_it_never_sent() {
    // Upstream #901: they stayed in the queue and went out with the next prompt.
    let fake = serve(vec![late(&[failure()]), responses_text("Done.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("start", nothing()).unwrap();
    requested(&fake, 1);
    for text in ["same", "later", "same"] {
        chat.send(text, nothing()).unwrap();
    }
    wait(&mut chat);
    assert!(matches!(chat.conv.entries.last(), Some(Entry::Note { error: true, .. })), "{:?}", chat.conv.entries);
    assert_eq!(std::mem::take(&mut chat.returned), ["same", "later", "same"]);
    assert!(chat.queued.is_empty());

    chat.send("new prompt", nothing()).unwrap();
    wait(&mut chat);
    let reqs = fake.requests.lock().unwrap().clone();
    let sent = reqs[1].body["input"].to_string();
    assert!(sent.contains("new prompt") && !sent.contains("later"), "{sent}");
}

#[test]
fn a_message_sent_during_the_last_step_starts_the_next_turn() {
    let fake = serve(vec![
        late(&[
            json!({"type": "response.output_item.done", "output_index": 0, "item":
        {"type": "message", "id": "m", "role": "assistant", "content": [{"type": "output_text", "text": "One."}]}}),
            json!({"type": "response.completed", "response": {"status": "completed", "usage": usage()}}),
        ]),
        responses_text("Two."),
    ]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("start", nothing()).unwrap();
    requested(&fake, 1);
    chat.send("and this", nothing()).unwrap();
    wait(&mut chat);
    assert!(chat.returned.is_empty() && chat.queued.is_empty());
    let e = &chat.conv.entries;
    assert_eq!(
        e[1..],
        [
            Entry::Reply("One.".into()),
            Entry::User { text: "and this".into(), queued: false, shared: false },
            Entry::Reply("Two.".into())
        ]
    );
}
