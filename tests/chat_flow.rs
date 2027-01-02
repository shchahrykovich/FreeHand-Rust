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

/// The conversation without the times of its messages and work blocks, which differ between the live turn and its
/// journal.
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
            Entry::User { text, queued, shared, at } => {
                assert!(at.is_some(), "{text}");
                Entry::User { text: text.clone(), queued: *queued, shared: *shared, at: None }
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
    let e = &untimed(&chat.conv.entries);
    assert_eq!(e[0], Entry::User { text: "say hi".into(), queued: false, shared: false, at: None });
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
    assert_eq!(untimed(&again.conv.entries), *e);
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
    let e = &untimed(&chat.conv.entries);
    assert!(e.contains(&Entry::User { text: "also this".into(), queued: true, shared: false, at: None }), "{e:?}");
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
fn the_first_message_uses_the_model_shown_and_not_a_default_chosen_meanwhile() {
    // Upstream #1246: another window or the terminal can change the default between the last look and Send.
    let fake = serve(vec![responses_text("ok")]);
    setup();
    let work = tempfile::tempdir().unwrap();
    let mut shown = overrides(&fake);
    shown.remove("model");
    let before = freehand::session::load_settings().get("model").cloned().unwrap_or(json!("gpt-6.1-sol"));
    freehand::session::save_setting("model", json!("gpt-6.1-sol")).unwrap();
    let cwd = work.path().canonicalize().unwrap();
    freehand::session::set_trust(&cwd, true).unwrap();
    let mut chat = Chat::new_with(&cwd, true, shown);
    assert_eq!(chat.model(), "gpt-6.1-sol");
    freehand::session::save_setting("model", json!("gpt-6.2-astra")).unwrap();
    let sent = chat.send("hi", nothing());
    freehand::session::save_setting("model", before).unwrap();
    sent.unwrap();
    wait(&mut chat);
    assert_eq!(fake.requests.lock().unwrap()[0].body["model"], "gpt-6.1-sol");
    assert_eq!(chat.model(), "gpt-6.1-sol");
    assert_eq!(chat.cfg["workdir"], json!(cwd.to_string_lossy()));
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

#[test]
fn try_again_goes_on_from_the_failed_request_without_another_message() {
    // Upstream #1150.
    let failure = Reply::Status(401, r#"{"error": {"message": "bad key"}}"#.into());
    let fake = serve(vec![responses_call("c1", "echo hi"), failure, late(&[]), responses_text("Recovered.")]);
    let (_work, mut chat) = new_chat(&fake);
    assert_eq!(chat.failed_turn(), None);
    chat.send("check this", nothing()).unwrap();
    assert_eq!(chat.failed_turn(), None, "it is at work");
    wait(&mut chat);
    assert!(matches!(chat.conv.entries.last(), Some(Entry::Note { error: true, .. })), "{:?}", chat.conv.entries);
    let turn = chat.failed_turn().expect("a failed request can be tried again");
    let dir = chat.dir.clone().unwrap();
    assert_eq!(Chat::open(&dir).unwrap().failed_turn(), Some(turn), "after a restart too");

    chat.resume(turn, nothing()).unwrap();
    assert!(chat.resume(turn, nothing()).is_err() && chat.queued.is_empty(), "a second click is not a message");
    wait(&mut chat);
    assert_eq!(chat.conv.entries.last(), Some(&Entry::Reply("Recovered.".into())));
    assert_eq!(chat.failed_turn(), None);
    assert!(chat.resume(turn, nothing()).unwrap_err().contains("no longer current"));
    let e = &chat.conv.entries;
    assert!(!e.iter().any(|e| matches!(e, Entry::Note { .. })), "the failure is over: {e:?}");
    assert_eq!(e.iter().filter(|e| matches!(e, Entry::User { .. })).count(), 1);
    let records: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("messages.json")).unwrap()).unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1, "no message to rewind to was added");
    let last = fake.requests.lock().unwrap().last().unwrap().body["input"].to_string();
    assert!(last.contains("hi\\n[exit 0"), "the finished command is not run again: {last}");
}

/// A conversation whose second message did not fit, and whose summary failed.
fn with_a_failed_summary(rest: Vec<Reply>) -> (Fake, tempfile::TempDir, Chat) {
    let mut replies = vec![responses_text(&"Earlier report. ".repeat(1000)), too_long(), responses_empty()];
    replies.extend(rest);
    let fake = serve(replies);
    setup();
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    freehand::session::set_trust(&cwd, true).unwrap();
    let mut settings = overrides(&fake);
    settings.insert("compaction".into(), json!({"keep_recent_tokens": 400, "enabled": false}));
    let mut chat = Chat::new_with(&cwd, true, settings);
    for text in ["Prepare the report", "Check the saved report"] {
        chat.send(text, nothing()).unwrap();
        wait(&mut chat);
    }
    (fake, work, chat)
}

#[test]
fn a_failed_summary_is_retried_from_the_window_without_another_message() {
    // Upstream #1537.
    let (fake, _work, mut chat) =
        with_a_failed_summary(vec![responses_text("Report ready"), responses_text("Checked.")]);
    let turn = chat.failed_turn().expect("a failed summary can be tried again");
    let dir = chat.dir.clone().unwrap();
    let last = |chat: &Chat| match chat.conv.entries.last() {
        Some(Entry::Note { text, error: true }) => text.clone(),
        other => panic!("{other:?}"),
    };
    assert!(last(&chat).starts_with("the context no longer fits"), "{}", last(&chat));
    let reopened = Chat::open(&dir).unwrap();
    assert_eq!((reopened.failed_turn(), last(&reopened)), (Some(turn), last(&chat)), "after a restart too");

    chat.resume(turn, nothing()).unwrap();
    wait(&mut chat);
    assert_eq!(chat.conv.entries.last(), Some(&Entry::Reply("Checked.".into())));
    assert_eq!((chat.failed_turn(), fake.requests.lock().unwrap().len()), (None, 5));
    for entries in [&chat.conv.entries, &Chat::open(&dir).unwrap().conv.entries] {
        assert!(!entries.iter().any(|e| matches!(e, Entry::Note { .. })), "the failure is over: {entries:?}");
        assert_eq!(entries.iter().filter(|e| matches!(e, Entry::User { .. })).count(), 2);
    }
}

#[test]
fn a_failed_summary_is_retried_from_the_terminal_once() {
    let (fake, work, chat) = with_a_failed_summary(vec![responses_text("Report ready"), responses_text("Checked.")]);
    let dir = chat.dir.clone().unwrap();
    drop(chat);
    let mut repl = freehand::repl::Repl::open(&dir, work.path()).unwrap();
    let sent = || fake.requests.lock().unwrap().len();
    repl.retry_compaction("now");
    assert_eq!(sent(), 3, "it takes no argument");
    repl.retry_compaction("");
    assert_eq!((repl.agent.meta["status"].as_str(), sent()), (Some("idle"), 5));
    repl.retry_compaction("");
    assert_eq!(sent(), 5, "there is nothing to retry any more");
    let records: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("messages.json")).unwrap()).unwrap();
    assert_eq!(records.as_array().unwrap().len(), 2, "no message was added");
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
    let e = &untimed(&chat.conv.entries);
    assert_eq!(
        e[1..],
        [
            Entry::Reply("One.".into()),
            Entry::User { text: "and this".into(), queued: false, shared: false, at: None },
            Entry::Reply("Two.".into())
        ]
    );
}

#[test]
fn a_stop_that_lands_after_the_reply_gives_back_what_was_waiting() {
    // Upstream c06e746: the waiting message started a new turn, right after the person had pressed Stop.
    let fake = serve(vec![responses_text("One."), responses_text("Two.")]);
    let (_work, mut chat) = new_chat(&fake);
    let (tx, over) = std::sync::mpsc::channel();
    let report = move || {
        let _ = tx.send(());
    };
    chat.send("start", Arc::new(report)).unwrap();
    // the reply is complete when the worker reports nothing more; the window has not looked at the result yet
    let t0 = Instant::now();
    while over.recv_timeout(Duration::from_millis(500)).is_ok() {
        assert!(t0.elapsed() < Duration::from_secs(10), "the turn did not end");
    }
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    chat.send("and this", nothing()).unwrap();
    assert_eq!(chat.queued, ["and this"]);
    chat.stop();
    wait(&mut chat);
    assert_eq!(std::mem::take(&mut chat.returned), ["and this"]);
    assert!(chat.queued.is_empty());
    assert_eq!(fake.requests.lock().unwrap().len(), 1, "nothing is sent after Stop");

    chat.send("go on", nothing()).unwrap();
    wait(&mut chat);
    let sent = fake.requests.lock().unwrap()[1].body["input"].to_string();
    assert!(sent.contains("go on") && !sent.contains("and this"), "{sent}");
}

fn ask(extra: Value) -> Reply {
    let mut args = json!({"questions": [{"title": "Export format?", "options": ["CSV", "JSON"]},
                                        {"title": "File name?"}]});
    args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    Reply::Sse(sse(&[
        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "function_call", "id": "fc",
            "call_id": "ask_1", "name": "request_user_input", "arguments": args.to_string()}}),
        json!({"type": "response.completed", "response": {"status": "completed", "usage": usage()}}),
    ]))
}

/// A reply that comes a moment after its request.
fn late_text(text: &str) -> Reply {
    let content = json!([{"type": "output_text", "text": text}]);
    late(&[
        json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "message", "id": "m", "role": "assistant", "content": content}}),
        json!({"type": "response.completed", "response": {"status": "completed", "usage": usage()}}),
    ])
}

/// Wait until the model has asked, and return the request's id.
fn asked(chat: &mut Chat) -> String {
    let t0 = Instant::now();
    loop {
        chat.poll();
        if let Some(q) = chat.questions.pending().first() {
            return q.id.clone();
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "no question");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The result the model got for the question it asked first.
fn ask_result(fake: &Fake) -> String {
    let reqs = fake.requests.lock().unwrap();
    let input = reqs[1].body["input"].as_array().unwrap().clone();
    let result = input.iter().find(|i| i["type"] == "function_call_output").unwrap();
    result["output"].as_str().unwrap().to_string()
}

fn tool_names(r: &Req) -> Vec<String> {
    r.body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
}

fn texts(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|v| v.to_string()).collect())
}

#[test]
fn a_question_does_not_stop_the_model_and_a_late_answer_is_a_new_message() {
    let fake = serve(vec![ask(json!({})), late_text("Exporter ready."), responses_text("Using CSV.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    let id = asked(&mut chat);
    chat.questions.draft(&id, true);
    wait(&mut chat);
    assert_eq!(chat.questions.pending().len(), 1, "a request with a draft outlives its turn");
    assert_eq!(ask_result(&fake), format!("{{\"status\": \"pending\", \"request_id\": \"{id}\"}}"));
    let first = fake.requests.lock().unwrap()[0].clone();
    assert_eq!(tool_names(&first), ["bash", "request_user_input"]);
    assert!(first.body["instructions"].as_str().unwrap().contains("Tools: bash, request_user_input."));

    assert!(chat.answer(&id, texts(&["CSV"]), nothing()).is_err(), "one answer is missing");
    chat.answer(&id, texts(&["CSV", " report.csv "]), nothing()).unwrap();
    wait(&mut chat);
    assert!(chat.questions.pending().is_empty());
    assert!(chat.answer(&id, texts(&["JSON", "x"]), nothing()).is_err(), "it is answered once");
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    let last = reqs[2].body["input"].as_array().unwrap().last().unwrap().clone();
    let reply = format!("Reply to {id}:\nExport format?\nCSV\nFile name?\nreport.csv");
    assert_eq!((&last["role"], &last["content"][0]["text"]), (&json!("user"), &json!(reply)));

    let e = &chat.conv.entries;
    let Entry::Work(w) = &e[1] else { panic!("{e:?}") };
    let step = Step::Question {
        title: "Export format? · File name?".into(),
        answer: "Sent to the conversation".into(),
        status: Some("Asked".into()),
    };
    assert_eq!(w.steps, [step]);
    let again = Chat::open(&chat.dir.clone().unwrap()).unwrap();
    assert_eq!(untimed(&again.conv.entries), untimed(e), "the journal has it too");
}

#[test]
fn a_question_nobody_began_to_answer_expires_with_the_reply() {
    // Upstream #1156: the model went on without it, and its card stayed for a decision already taken.
    let fake = serve(vec![ask(json!({})), late_text("I took CSV."), responses_text("OK")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    let id = asked(&mut chat);
    wait(&mut chat);
    assert!(chat.questions.pending().is_empty());
    assert!(chat.answer(&id, texts(&["CSV", "a.csv"]), nothing()).unwrap_err().contains("no longer pending"));
    assert_eq!(fake.requests.lock().unwrap().len(), 2);
}

#[test]
fn a_question_stays_open_when_the_request_after_it_fails() {
    let failure = Reply::Status(401, r#"{"error": {"message": "bad key"}}"#.into());
    let fake = serve(vec![ask(json!({})), failure]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    wait(&mut chat);
    assert!(chat.failed_turn().is_some());
    assert_eq!(chat.questions.pending().len(), 1);
}

#[test]
fn a_call_that_waits_for_an_open_question_shows_its_titles() {
    let fake = serve(vec![ask(json!({})), ask(json!({})), responses_text("Done.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    wait(&mut chat);
    let Entry::Work(w) = &chat.conv.entries[1] else { panic!("{:?}", chat.conv.entries) };
    let status = |s: &Step| match s {
        Step::Question { status, .. } => status.clone().unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(w.steps.iter().map(status).collect::<Vec<_>>(), ["Asked", "Pending"], "it is not asked twice");
    let mut conv = freehand::conversation::Conversation::default();
    let mut call = |args: Value, result: &str| {
        conv.apply("tool_start", &json!({"name": "request_user_input", "args": args}), 1.0);
        conv.apply("tool_end", &json!({"name": "request_user_input", "result": result}), 2.0);
    };
    call(json!({"questions": [{"title": "A?"}, {"title": "B?"}]}), r#"{"status": "pending", "request_id": "x1"}"#);
    call(json!({"request_id": "x1", "wait": true}), r#"{"status": "skipped", "request_id": "x1"}"#);
    let Entry::Work(w) = &conv.entries[0] else { panic!("{:?}", conv.entries) };
    assert!(w.steps.iter().all(|s| matches!(s, Step::Question { title, .. } if title == "A? · B?")), "{:?}", w.steps);
}

#[test]
fn a_question_that_waits_is_answered_only_by_its_answer() {
    let fake = serve(vec![ask(json!({"wait": true})), responses_text("Done.")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    let id = asked(&mut chat);
    assert!(chat.waits_for_answer());
    chat.send("Also add tests", nothing()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.requests.lock().unwrap().len(), 1, "a message is not an answer");
    chat.answer(&id, texts(&["JSON", "größe.json"]), nothing()).unwrap();
    wait(&mut chat);
    let expected = format!(
        "{{\"status\": \"answered\", \"request_id\": \"{id}\", \"answers\": [{{\"question\": \"Export format?\", \
         \"answer\": \"JSON\"}}, {{\"question\": \"File name?\", \"answer\": \"größe.json\"}}]}}"
    );
    assert_eq!(ask_result(&fake), expected);
    assert!(fake.requests.lock().unwrap()[1].body["input"].to_string().contains("Also add tests"));
}

#[test]
fn a_wrong_question_is_an_error_for_the_model_and_a_question_can_be_skipped() {
    let fake = serve(vec![ask(json!({"wait": "false"})), ask(json!({"wait": true})), responses_text("OK")]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    let id = asked(&mut chat);
    chat.answer(&id, None, nothing()).unwrap();
    wait(&mut chat);
    let error =
        "request_user_input: the tool call failed (ValueError: expected questions and an optional boolean wait)";
    assert_eq!(ask_result(&fake), error);
    let last = fake.requests.lock().unwrap()[2].body["input"].to_string();
    assert!(last.contains("skipped"), "{last}");
    let again = Chat::open(&chat.dir.clone().unwrap()).unwrap();
    assert_eq!(untimed(&again.conv.entries), untimed(&chat.conv.entries));
}

#[test]
fn stopping_the_turn_dismisses_its_question() {
    let fake = serve(vec![ask(json!({"wait": true}))]);
    let (_work, mut chat) = new_chat(&fake);
    chat.send("Add export", nothing()).unwrap();
    let id = asked(&mut chat);
    chat.stop();
    assert!(chat.answer(&id, texts(&["CSV", "stale.csv"]), nothing()).is_err());
    wait(&mut chat);
    assert!(chat.questions.pending().is_empty());
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    let again = Chat::open(&chat.dir.clone().unwrap()).unwrap();
    for conv in [&chat.conv, &again.conv] {
        let Entry::Work(w) = &conv.entries[1] else { panic!("{:?}", conv.entries) };
        assert!(matches!(&w.steps[0], Step::Question { status: Some(s), .. } if s == "stopped"), "{:?}", w.steps);
    }
}

#[test]
fn a_script_neither_sees_the_question_tool_nor_can_use_it() {
    let fake = serve(vec![responses_text("Ready."), ask(json!({"wait": true})), responses_text("Done.")]);
    let (_tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    std::fs::write(root.join("prompt.md"), "Tool: bash.\n").unwrap();
    let mut a = agent(&root);
    a.user_input = Some(Arc::new(freehand::questions::Questions::default()));
    a.start().unwrap();
    a.submit("hello", vec![], true).unwrap();
    a.submit_with("go on alone", vec![], true, false, |_| {}).unwrap();
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs[0].body["instructions"], "Tools: bash, request_user_input.\n");
    assert_eq!((&reqs[1].body["instructions"], tool_names(&reqs[1])), (&json!("Tool: bash.\n"), vec!["bash".into()]));
    assert!(reqs[2].body["input"].to_string().contains("unknown tool request_user_input"));
}
