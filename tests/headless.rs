//! `freehand -p` as a script sees it: the real binary, its exit code, stdout and stderr. The model is a fake server.

mod common;

use common::*;
use freehand::session;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A person's machine: a home of its own, a project folder, no keys and no trust.
struct Machine {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

fn machine() -> Machine {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (home, work) = (root.join("home"), root.join("work"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    Machine { _tmp: tmp, home, work }
}

impl Machine {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_freehand"));
        c.args(args).current_dir(&self.work).env("HOME", &self.home).env("FREEHAND_HOME", self.home.join(".freehand"));
        for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "OPENAI_BASE_URL"] {
            c.env_remove(key);
        }
        c.env(KEY_ENV, KEY).stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Run {
        Run::of(self.command(args).output().unwrap())
    }

    fn sessions(&self) -> Vec<PathBuf> {
        let dir = std::fs::read_dir(self.home.join(".freehand/sessions"));
        dir.map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default()
    }

    /// Write the settings: *extra* and the fake server as the service.
    fn configure(&self, fake: &Fake, extra: Value) {
        let mut settings = json!({"model": "gpt-6.1-sol", "api_base": format!("{}/v1", fake.base),
            "api_key_env": KEY_ENV});
        settings.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        std::fs::create_dir_all(self.home.join(".freehand")).unwrap();
        std::fs::write(self.home.join(".freehand/config.json"), settings.to_string()).unwrap();
    }

    /// The one session that is not *original*.
    fn copy_of(&self, original: &Path) -> PathBuf {
        let others: Vec<PathBuf> = self.sessions().into_iter().filter(|d| d != original).collect();
        assert_eq!(others.len(), 1, "{others:?}");
        others[0].clone()
    }
}

fn id(d: &Path) -> &str {
    d.file_name().unwrap().to_str().unwrap()
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn of(o: Output) -> Run {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        Run { code: o.status.code().unwrap_or(-1), out: text(&o.stdout), err: text(&o.stderr) }
    }

    fn events(&self) -> Vec<Value> {
        self.out.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not JSON: {l}"))).collect()
    }
}

#[test]
fn persistent_on_a_model_without_it_is_refused_before_a_session_is_made() {
    let m = machine();
    let r = m.run(&["-p", "go", "--model", "gpt-6.2-astra", "--effort", "persistent"]);
    assert_eq!((r.code, r.out.as_str()), (2, ""), "{}", r.err);
    let wanted = "gpt-6.2-astra takes the reasoning effort none, low, medium, high, xhigh, max.";
    assert!(r.err.contains(wanted), "{}", r.err);
    assert!(m.sessions().is_empty());
    let gateway = ["--api-base", "https://gateway.example/v1", "--effort", "persistent"];
    assert_eq!(m.run(&[&["-p", "go", "--model", "gpt-6.3-astra"], &gateway[..]].concat()).code, 2);
}

/// A machine with one finished session, and a server that has *next* to say.
fn after_a_task(next: &str) -> (Machine, Fake, PathBuf) {
    let fake = serve(vec![responses_text("first done"), responses_text(next)]);
    let m = machine();
    m.configure(&fake, json!({}));
    let r = m.run(&["-p", "first task"]);
    assert_eq!((r.code, r.out.as_str()), (0, "first done\n"), "{}", r.err);
    let original = m.sessions().remove(0);
    (m, fake, original)
}

#[test]
fn a_fork_in_print_mode_goes_on_in_a_copy_and_leaves_the_session_as_it_was() {
    for by_id in [true, false] {
        let (m, fake, original) = after_a_task("second answer");
        let before = std::fs::read(original.join("transcript.json")).unwrap();
        // a turn that runs in the picked session elsewhere does not matter to the copy
        let _busy = session::locked(&original).unwrap();
        let picked = if by_id { vec!["--resume", id(&original)] } else { vec!["-c"] };
        let r = m.run(&[&picked[..], &["--fork", "-p", "second task"]].concat());
        assert_eq!((r.code, r.out.as_str()), (0, "second answer\n"), "{}", r.err);
        let copy = m.copy_of(&original);
        assert!(r.err.contains(&format!("Forked {} into {}.", id(&original), id(&copy))), "{}", r.err);
        assert_eq!(std::fs::read(original.join("transcript.json")).unwrap(), before);
        assert!(session::info(&copy).unwrap().title.ends_with("(branch)"));
        let sent = fake.requests.lock().unwrap()[1].body["input"].to_string();
        assert!(sent.contains("first task") && sent.contains("second task"), "{sent}");
        assert!(json!(transcript(&copy)).to_string().contains("second task"));
    }
}

#[test]
fn a_fork_in_print_mode_names_the_copy_in_the_events() {
    let (m, _fake, original) = after_a_task("second answer");
    let r = m.run(&["--resume", id(&original), "--fork", "-p", "second task", "--json"]);
    let (events, copy) = (r.events(), m.copy_of(&original));
    assert_eq!((&events[0]["id"], &events[0]["resumed"]), (&json!(id(&copy)), &json!(true)));
    let last = events.last().unwrap();
    assert_eq!((&last["status"], &last["session"]), (&json!("replied"), &events[0]["path"]));
}

#[test]
fn a_fork_copies_only_whole_journal_lines() {
    let (m, _fake, original) = after_a_task("second answer");
    let journal = original.join("log/journal.jsonl");
    let mut f = std::fs::OpenOptions::new().append(true).open(&journal).unwrap();
    f.write_all(br#"{"ts": 1, "kind": "assistant", "text": "written by another turn"#).unwrap();
    let before = std::fs::read(&journal).unwrap();
    assert_eq!(m.run(&["--resume", id(&original), "--fork", "-p", "second task"]).code, 0);
    assert!(std::fs::read(&journal).unwrap() == before, "the source keeps its unfinished line");
    let copy = m.copy_of(&original);
    let copied = std::fs::read_to_string(copy.join("log/journal.jsonl")).unwrap();
    let records: Vec<Value> = copied.lines().map(|l| serde_json::from_str(l).expect(l)).collect();
    assert!(records.iter().any(|r| r["kind"] == "user" && r["text"] == "second task"));
    assert!(!copied.contains("written by another turn"));
    let names = std::fs::read_dir(copy.join("log")).unwrap().map(|e| e.unwrap().file_name());
    assert!(!names.into_iter().any(|n| n.to_string_lossy().ends_with(".tmp")));
}

/// The failure's words on stderr and the code of the only event on stdout.
fn startup_error(r: &Run) -> String {
    let events = r.events();
    assert_eq!((r.code, events.len()), (2, 1), "{} {}", r.out, r.err);
    let e = &events[0];
    assert_eq!((&e["type"], &e["status"]), (&json!("result"), &json!("error")));
    assert_eq!(e["summary"], r.err.trim());
    let keys: Vec<&String> = e.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["type", "status", "error_code", "summary"]);
    e["error_code"].as_str().unwrap().to_string()
}

#[test]
fn a_task_that_cannot_start_still_has_one_result_with_its_reason() {
    let m = machine();
    assert_eq!(startup_error(&m.run(&["-p", "-", "--json"])), "empty_task");
    assert_eq!(startup_error(&m.run(&["--resume", "nothing", "-p", "hi", "--json"])), "session_not_found");
    assert_eq!(startup_error(&m.run(&["--fork", "--resume", "nothing", "-p", "hi", "--json"])), "session_not_found");
    assert_eq!(startup_error(&m.run(&["--provider", "openai-chat", "-p", "hi", "--json"])), "invalid_request");
    let effort = ["--model", "gpt-6.2-astra", "--effort", "persistent"];
    assert_eq!(startup_error(&m.run(&[&effort[..], &["-p", "hi", "--json"]].concat())), "invalid_request");
    assert_eq!(startup_error(&m.run(&["-p", "hi", "--json"])), "credentials");
    assert!(m.sessions().is_empty(), "nothing is left of a task that did not start");

    let sessions = m.home.join(".freehand/sessions");
    for name in ["example-1", "example-2"] {
        std::fs::create_dir_all(sessions.join(name)).unwrap();
    }
    assert_eq!(startup_error(&m.run(&["--resume", "example", "-p", "hi", "--json"])), "session_not_unique");
    assert_eq!(m.sessions().len(), 2, "an ambiguous id starts no new session");

    let rules = json!({"gateway": {"api_base": "https://gateway.example/v1", "model_providers": {"x": "copilot"}}});
    std::fs::write(m.home.join(".freehand/config.json"), rules.to_string()).unwrap();
    assert_eq!(startup_error(&m.run(&["-p", "hi", "--json"])), "invalid_settings");
    assert_eq!(m.sessions().len(), 2, "wrong gateway rules start no session");
    std::fs::write(m.home.join(".freehand/config.json"), "{broken").unwrap();
    assert_eq!(startup_error(&m.run(&["-p", "hi", "--json"])), "invalid_settings");
    let plain = m.run(&["-p", "hi"]);
    assert_eq!((plain.code, plain.out.as_str()), (2, ""), "without --json only stderr has it");
}

const TRUST: &str = "Do you trust the files in this folder?";

/// Run it as from a terminal, and stop it when it asks about the folder: a new session would come next.
fn run_in_a_terminal(m: &Machine, args: &[&str]) -> Run {
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut master, mut slave) = (-1, -1);
    let none = std::ptr::null_mut();
    // SAFETY: openpty writes two new descriptors, which the OwnedFds then close; its other arguments may be null.
    let (_master, slave) = unsafe {
        assert_eq!(libc::openpty(&mut master, &mut slave, none, none.cast(), none.cast()), 0);
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    let mut child = m.command(args).stdin(slave).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut err = String::new();
    for line in BufReader::new(child.stderr.take().unwrap()).lines() {
        err += &(line.unwrap() + "\n");
        if err.contains(TRUST) {
            child.kill().unwrap();
            break;
        }
    }
    Run { code: child.wait().unwrap().code().unwrap_or(-1), out: String::new(), err }
}

#[test]
fn an_interactive_resume_without_one_match_never_starts_a_new_session() {
    // Upstream #1435: the message went to an empty session, and the error was gone under the welcome.
    let m = machine();
    let sessions = m.home.join(".freehand/sessions");
    for name in ["20261231-090000-aaaaaa", "20261231-090001-bbbbbb"] {
        std::fs::create_dir_all(sessions.join(name)).unwrap();
    }
    let (missing, ambiguous) = ("No single session matches 'missing'.", "'20261231' is ambiguous.");
    for (args, error) in [
        (&["--resume", "missing"][..], missing),
        (&["--resume", "20261231", "now apply it to the rest"], ambiguous),
        (&["--fork", "--resume", "missing", "now apply it to the rest"], missing),
        (&["--fork", "--resume", "20261231"], ambiguous),
    ] {
        let r = run_in_a_terminal(&m, args);
        assert_eq!((r.code, r.err.trim()), (2, error), "{args:?}");
        assert_eq!(m.sessions().len(), 2, "{args:?}");
    }
    // without an id there may be nothing to go on with: a new session is offered
    let r = run_in_a_terminal(&m, &["-c"]);
    assert!(r.err.contains(TRUST), "{} {}", r.code, r.err);
}

#[test]
fn a_missing_key_does_not_echo_the_name_of_a_custom_variable() {
    let m = machine();
    let name = "EXAMPLE_UNCONFIGURED_NAME";
    for (provider, login) in [("anthropic", "freehand login anthropic"), ("openai-responses", "freehand login openai")]
    {
        let r = m.run(&["--provider", provider, "--api-key-env", name, "-p", "hi", "--json"]);
        assert!(!r.err.contains(name) && !r.out.contains(name), "{}", r.err);
        assert!(r.err.contains(login) && r.err.contains("the configured key variable"), "{}", r.err);
        assert_eq!(startup_error(&r), "credentials");
    }
    let r = m.run(&["--provider", "anthropic", "-p", "hi"]);
    assert!(r.err.contains("or set ANTHROPIC_API_KEY."), "{}", r.err);
}

#[test]
fn a_session_that_cannot_go_on_ends_its_events_with_the_reason() {
    let (m, fake, original) = after_a_task("must not be asked");
    let busy = session::locked(&original).unwrap();
    let args = ["--resume", id(&original), "-p", "must not be sent"];
    let r = m.run(&[&args[..], &["--json"]].concat());
    let events = r.events();
    assert_eq!((r.code, events.len(), &events[0]["type"]), (2, 2, &json!("session")));
    let summary = events[1]["summary"].as_str().unwrap();
    assert!(summary.contains("already running") && r.err.contains(summary), "{}", r.err);
    assert_eq!((&events[1]["error_code"], &events[1]["session"]), (&json!("session_busy"), &events[0]["path"]));
    let plain = m.run(&args);
    assert!(plain.code == 2 && plain.out.is_empty() && plain.err.contains("already running"), "{}", plain.err);
    drop(busy);

    // the session's own service, and no key for it any more
    let path = original.join("config.json");
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["api_base"] = json!("https://api.openai.com/v1");
    config["api_key_env"] = json!("OPENAI_API_KEY");
    std::fs::write(&path, config.to_string()).unwrap();
    let r = m.run(&[&args[..], &["--json"]].concat());
    let last = r.events().pop().unwrap();
    assert_eq!((r.code, &last["error_code"], &last["status"]), (2, &json!("credentials"), &json!("error")));
    assert!(r.err.contains("Not signed in") && last["session"].is_string(), "{}", r.err);
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
}

#[test]
fn an_interrupted_run_ends_its_events_with_a_result() {
    let work = || responses_call("call_1", "sleep 20");
    let fake = serve(vec![work(), responses_text("done"), work()]);
    let m = machine();
    m.configure(&fake, json!({}));
    for (first, args) in [(true, vec!["-p", "run it", "--json"]), (false, vec!["-c", "-p", "again", "--json"])] {
        if !first {
            assert_eq!(m.run(&["-c", "-p", "go on"]).code, 0);
        }
        let mut child = m.command(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map(|l| l.unwrap());
        let mut events: Vec<Value> = vec![];
        while events.last().is_none_or(|e| e["type"] != "tool_start") {
            events.push(serde_json::from_str(&lines.next().expect("a tool_start event")).unwrap());
        }
        assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
        events.extend(lines.map(|l| serde_json::from_str::<Value>(&l).unwrap()));
        assert_eq!(child.wait().unwrap().code(), Some(130));
        let last = events.last().unwrap();
        assert_eq!((&last["type"], &last["status"]), (&json!("result"), &json!("interrupted")), "{last}");
        assert_eq!((&last["summary"], &last["session"]), (&json!("interrupted by the user"), &events[0]["path"]));
        assert!(last["usage"]["model_calls"].is_number());
    }
}

#[test]
fn the_session_list_shows_when_the_person_last_wrote() {
    // Upstream 6bffa4d: the list is in this order, but it showed when each session's counters were last saved.
    let m = machine();
    let now = freehand::util::now();
    let mut wanted = vec![];
    for (name, asked) in [("20260101-000000-aaaa", now - 600.0), ("20260101-000000-bbbb", now - 7200.0)] {
        let d = m.home.join(".freehand/sessions").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("session.json"), json!({"id": name, "cwd": m.work, "interactive": true}).to_string())
            .unwrap();
        std::fs::write(d.join("messages.json"), json!([{"time": asked, "text": "hello"}]).to_string()).unwrap();
        let at = chrono::DateTime::from_timestamp(asked as i64, 0).unwrap().with_timezone(&chrono::Local);
        wanted.push(format!("{name}  {}", at.format("%Y-%m-%d %H:%M")));
    }
    let r = m.run(&["sessions", "--all"]);
    let shown: Vec<String> = r.out.lines().map(|l| l.chars().take(38).collect()).collect();
    assert_eq!(shown, wanted, "{}", r.err);
}

/// What the person said: in the journal, in the conversation the window shows, and the records of messages.json.
fn history(d: &Path) -> (Vec<String>, Vec<String>, Vec<Value>) {
    use freehand::conversation::{Conversation, Entry};
    let journal = session::journal(d);
    let said = journal.iter().filter(|e| e["kind"] == "user").map(|e| session::user_text(e["text"].as_str().unwrap()));
    let shown = Conversation::load(d).entries.into_iter().filter_map(|e| match e {
        Entry::User { text, .. } => Some(text),
        _ => None,
    });
    let records = std::fs::read_to_string(d.join("messages.json")).unwrap_or("[]".into());
    (said.collect(), shown.collect(), serde_json::from_str(&records).unwrap())
}

#[test]
fn each_headless_turn_is_in_the_journal_and_has_its_message_record() {
    // Upstream #299: the first task was in neither, so a session list and a rewind did not know of it.
    let (m, _fake, d) = after_a_task("second answer");
    let (said, shown, records) = history(&d);
    assert_eq!((said.len(), &said, records.len()), (1, &shown, 1), "{said:?} {records:?}");
    let keys: Vec<&String> = records[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["items", "commit", "text", "time"], "the key order of the Python records");
    assert_eq!((&records[0]["items"], &records[0]["text"]), (&json!(0), &json!(said[0])));
    let before = transcript(&d).len();

    assert_eq!(m.run(&["--resume", id(&d), "-p", "second question"]).code, 0);
    let (now_said, shown, records) = history(&d);
    assert_eq!((&now_said, now_said.len(), &now_said[1]), (&shown, 2, &"second question".to_string()));
    assert_eq!((records.len(), &records[1]["text"]), (2, &json!("second question")));
    assert_eq!(records[1]["items"], json!(before));
}

#[test]
fn a_headless_turn_refused_as_busy_leaves_no_message_record() {
    let (m, fake, d) = after_a_task("must not be asked");
    let before = history(&d);
    let busy = session::locked(&d).unwrap();
    assert_eq!(m.run(&["--resume", id(&d), "-p", "not this one"]).code, 2);
    drop(busy);
    assert_eq!(history(&d), before);
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
}
