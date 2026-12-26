//! `freehand -p` as a script sees it: the real binary, its exit code, stdout and stderr. The model is a fake server.

mod common;

use common::*;
use std::path::PathBuf;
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

    fn sessions(&self) -> usize {
        std::fs::read_dir(self.home.join(".freehand/sessions")).map(|d| d.count()).unwrap_or(0)
    }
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
}

#[test]
fn persistent_on_a_model_without_it_is_refused_before_a_session_is_made() {
    let m = machine();
    let r = m.run(&["-p", "go", "--model", "gpt-6.2-astra", "--effort", "persistent"]);
    assert_eq!((r.code, r.out.as_str()), (2, ""), "{}", r.err);
    let wanted = "gpt-6.2-astra takes the reasoning effort none, low, medium, high, xhigh, max.";
    assert!(r.err.contains(wanted), "{}", r.err);
    assert_eq!(m.sessions(), 0);
    let gateway = ["--api-base", "https://gateway.example/v1", "--effort", "persistent"];
    assert_eq!(m.run(&[&["-p", "go", "--model", "gpt-6.3-astra"], &gateway[..]].concat()).code, 2);
}
