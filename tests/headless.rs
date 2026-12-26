//! `freehand -p` as a script sees it: the real binary, its exit code, stdout and stderr. The model is a fake server.

mod common;

use common::*;
use freehand::session;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        c.env(KEY_ENV, KEY).stdin(std::process::Stdio::null());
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
