//! The interactive session: a line editor, the conversation printed as it streams, Ctrl-C to stop a turn, and the
//! slash commands. The Python Freehand's full-screen interface (rewind, file snapshots, pickers, themes) is not ported;
//! the commands below act on the same session files.

use crate::cli::{record_message, watch_interrupts, Cli};
use crate::render::{self, Renderer};
use crate::runtime::agent::{Agent, TurnError};
use crate::runtime::providers::RESPONSES;
use crate::session;
use crate::util;
use rustyline::error::ReadlineError;
use serde_json::{json, Map, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const HELP: &[(&str, &str)] = &[
    ("/fork", "copy this conversation into a new session and go on there (also /branch)"),
    ("/context", "open the model's editable transcript in $EDITOR"),
    ("/thinking", "show the model's reasoning summaries: off, titles or full"),
    ("/export", "save this session as Markdown (/export notes.md)"),
    ("/new", "start a new session in this directory"),
    ("/resume", "switch to an earlier session (/resume ID)"),
    ("/rename", "give this session a title"),
    ("/status", "model, credentials, context and cost of this session"),
    ("/model", "switch the model (/model NAME)"),
    ("/effort", "reasoning effort: none, low, medium, high, xhigh or max"),
    ("/usage", "this session's tokens and cost"),
    ("/skills", "the skills a new session here is told about"),
    ("/help", "commands and keys"),
    ("/quit", "leave (Ctrl-D also works)"),
];

/// The first time in a folder: whether the person trusts what is in it. None when they backed out.
fn ask_trust(cwd: &Path) -> Option<bool> {
    eprintln!("Do you trust the files in this folder?\n  {}", session::project_key(cwd));
    eprintln!(
        "Either way, commands run with your permissions: Freehand has no sandbox. Use a container for code you do \
not trust."
    );
    eprintln!("  y  Yes, I trust this folder (its AGENTS.md and project skills are loaded)");
    eprintln!("  n  No (its AGENTS.md and project skills are left out)");
    let mut ed = rustyline::DefaultEditor::new().ok()?;
    loop {
        match ed.readline("trust? [y/n] ") {
            Ok(a) if a.trim().eq_ignore_ascii_case("y") => break set(cwd, true),
            Ok(a) if a.trim().eq_ignore_ascii_case("n") => break set(cwd, false),
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
}

fn set(cwd: &Path, trusted: bool) -> Option<bool> {
    if let Err(e) = session::set_trust(cwd, trusted) {
        eprintln!("{e}");
    }
    Some(trusted)
}

fn session_row(s: &session::Info) -> String {
    let cost = s.meta.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
    let cost = if cost >= 0.01 { format!(" · ${cost:.2}") } else { String::new() };
    let title = if s.title.is_empty() { "(no title)" } else { &s.title };
    format!("{title}  ({}, {} call{}{cost})", s.id(), s.turns, if s.turns != 1 { "s" } else { "" })
}

fn pick_session(cwd: &Path, wanted: Option<&str>, latest: bool) -> Option<PathBuf> {
    if let Some(w) = wanted.filter(|w| !w.is_empty()) {
        let found = session::find(w);
        if found.is_none() {
            eprintln!("No single session matches '{w}'.");
        }
        return found;
    }
    let found = session::for_cwd(cwd, true);
    if found.is_empty() {
        eprintln!("No earlier session in this directory; starting a new one.");
        return None;
    }
    if latest {
        return Some(found[0].path.clone());
    }
    for (i, s) in found.iter().take(20).enumerate() {
        eprintln!("{:>3}  {}", i + 1, session_row(s));
    }
    let mut ed = rustyline::DefaultEditor::new().ok()?;
    let answer = ed.readline("Resume which session? (number, Enter starts a new one) ").ok()?;
    let n: usize = answer.trim().parse().ok()?;
    found.get(n.checked_sub(1)?).map(|s| s.path.clone())
}

pub fn run_interactive(cwd: &Path, args: &Cli, overrides: Map<String, Value>) -> i32 {
    if !std::io::stdin().is_terminal() {
        eprintln!("The interactive session needs a terminal; use `freehand -p \"<task>\"` for scripts.");
        return 2;
    }
    let mut d =
        if args.cont || args.resume.is_some() { pick_session(cwd, args.resume.as_deref(), args.cont) } else { None };
    let resumed = d.is_some();
    if let (Some(old), true) = (&d, args.fork) {
        match session::fork(old) {
            Ok(new) => {
                eprintln!(
                    "Forked {} into {}.",
                    old.file_name().unwrap().to_string_lossy(),
                    new.file_name().unwrap().to_string_lossy()
                );
                d = Some(new);
            }
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }
    let d = match d {
        Some(d) => d,
        None => {
            if session::trust(cwd).is_none() && ask_trust(cwd).is_none() {
                return 0;
            }
            match session::create(Some(cwd), true, &overrides, true) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("Cannot create a session: {e}");
                    return 2;
                }
            }
        }
    };
    let mut app = match Repl::open(&d, cwd) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if resumed {
        let bound: Vec<&str> =
            ["provider", "api_base", "api_key_env"].into_iter().filter(|k| overrides.contains_key(*k)).collect();
        if !bound.is_empty() {
            // the transcript is in the session's provider format
            let flags: Vec<String> = bound.iter().map(|k| format!("--{}", k.replace('_', "-"))).collect();
            eprintln!("Ignored for a resumed session: {}.", flags.join(", "));
        }
        for (k, v) in overrides {
            if !bound.contains(&k.as_str()) {
                app.agent.cfg.insert(k, v); // model and effort apply to it, without becoming defaults
            }
        }
    }
    app.run(args.first.clone())
}

pub struct Repl {
    pub dir: PathBuf,
    pub cwd: PathBuf,
    pub agent: Agent,
    renderer: Arc<Mutex<Renderer>>,
    /// The next message is the session's first: it carries the context block.
    fresh: bool,
}

impl Repl {
    pub fn open(dir: &Path, cwd: &Path) -> Result<Repl, String> {
        let mut agent = Agent::new(dir).map_err(|e| e.to_string())?;
        agent.log_to_stderr = false;
        agent.login_hint = "`freehand login` (in another terminal)".into();
        agent.start()?;
        let renderer = Arc::new(Mutex::new(Renderer::stdout()));
        let r2 = renderer.clone();
        agent.observer = Some(Box::new(move |k, v| r2.lock().unwrap().observe(k, v)));
        let fresh = agent.items.is_empty();
        Ok(Repl { dir: dir.to_path_buf(), cwd: cwd.to_path_buf(), agent, renderer, fresh })
    }

    fn say(&self, text: &str) {
        self.renderer.lock().unwrap().dim(text);
    }

    fn trusted(&self) -> bool {
        self.agent.cfg.get("project_instructions") != Some(&json!(false))
    }

    fn banner(&self) {
        let info = session::info(&self.dir);
        let title = info.as_ref().map(|i| i.title.clone()).filter(|t| !t.is_empty());
        let mut r = self.renderer.lock().unwrap();
        r.line("1", &format!("Freehand {} (Rust) · {}", crate::runtime::agent::VERSION, self.cwd.display()));
        match title {
            Some(t) if !self.fresh => r.dim(&format!("Resumed: {t} · {} items", self.agent.items.len())),
            _ => r.dim("Type a message, /help for commands, Ctrl-C stops a turn, Ctrl-D leaves."),
        }
        r.dim(&render::status_text(&self.agent));
        drop(r);
        if let Some(problem) = session::credentials_problem(&self.agent.cfg) {
            self.renderer.lock().unwrap().warn(&problem);
        }
    }

    pub fn run(&mut self, first: Option<String>) -> i32 {
        self.banner();
        let mut ed = match rustyline::DefaultEditor::new() {
            Ok(e) => e,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        let history = crate::runtime::auth::home().join("history.txt");
        let _ = ed.load_history(&history);
        let mut pending = first;
        loop {
            let line = match pending.take() {
                Some(l) => l,
                None => match ed.readline("› ") {
                    Ok(l) => l,
                    Err(ReadlineError::Interrupted) => continue,
                    Err(ReadlineError::Eof) => break,
                    Err(e) => {
                        eprintln!("{e}");
                        break;
                    }
                },
            };
            let text = line.trim();
            if text.is_empty() {
                continue;
            }
            let _ = ed.add_history_entry(text);
            if let Some(rest) = text.strip_prefix('!') {
                self.shell(rest.trim());
            } else if text.starts_with('/') {
                match self.command(text) {
                    Flow::Quit => break,
                    Flow::Go => {}
                }
            } else {
                self.send(text);
            }
        }
        let _ = std::fs::create_dir_all(history.parent().unwrap());
        let _ = ed.save_history(&history);
        0
    }

    /// Run one turn.
    pub fn send(&mut self, text: &str) {
        let at = self.agent.items.len();
        let mut body = text.to_string();
        if self.fresh {
            body = session::context_block(&self.cwd, 40000, self.trusted()) + &body;
            self.fresh = false;
        }
        record_message(&self.dir, at, text);
        watch_interrupts(&self.agent.shared);
        let t0 = std::time::Instant::now();
        let result = self.agent.submit(&body, vec![], true);
        self.renderer.lock().unwrap().close_line();
        match result {
            Ok((status, summary)) => {
                if status == "replied" || status == "done" {
                    self.renderer.lock().unwrap().finish_reply(&summary);
                } else {
                    let mut r = self.renderer.lock().unwrap();
                    if status == "error" {
                        r.error(&summary);
                    } else {
                        r.warn(&format!("{status}: {summary}"));
                    }
                }
            }
            Err(TurnError::Cancelled) => {
                self.agent.interrupted();
                self.renderer.lock().unwrap().warn("Interrupted · tell the model what to do instead");
            }
            Err(e) => self.renderer.lock().unwrap().error(&e.to_string()),
        }
        let line = format!("{} · {:.0}s", render::status_text(&self.agent), t0.elapsed().as_secs_f64());
        self.say(&line);
    }

    /// `!command`: run it here and share what it printed with the model.
    fn shell(&mut self, command: &str) {
        if command.is_empty() {
            return;
        }
        let workdir = self
            .agent
            .cfg
            .get("workdir")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cwd.clone());
        let out = Command::new("bash")
            .arg("-lc")
            .arg(command)
            .current_dir(&workdir)
            .stdin(std::process::Stdio::null())
            .output();
        let (rc, output) = match out {
            Ok(o) => (
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr),
            ),
            Err(e) => (-1, e.to_string()),
        };
        {
            let mut r = self.renderer.lock().unwrap();
            r.line("35", &format!(" ! {command}"));
            for l in output.lines().take(40) {
                r.dim(&format!("   {l}"));
            }
            if rc != 0 {
                r.warn(&format!("   exit {rc}"));
            }
        }
        let shared = format!("I ran this command myself:\n$ {command}\n{}\n[exit {rc}]", output.trim_end());
        self.agent.add_user_context(&shared);
    }

    fn switch_to(&mut self, d: PathBuf) {
        match Repl::open(&d, &self.cwd) {
            Ok(new) => {
                *self = new;
                self.banner();
            }
            Err(e) => self.renderer.lock().unwrap().error(&e),
        }
    }

    /// Write keys of the in-memory config to the session's config.json, so a resumed session keeps them.
    fn save_config(&self, keys: &[&str]) {
        let path = self.dir.join("config.json");
        let mut data = util::read_json(&path).unwrap_or(json!({}));
        for k in keys {
            data[*k] = self.agent.cfg.get(*k).cloned().unwrap_or(Value::Null);
        }
        let _ = util::write_json_ascii(&path, &data);
    }

    fn command(&mut self, text: &str) -> Flow {
        let (name, arg) = text.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((text, ""));
        match name {
            "/quit" | "/exit" | "/q" => return Flow::Quit,
            "/help" | "/?" => {
                let mut r = self.renderer.lock().unwrap();
                for (c, about) in HELP {
                    r.dim(&format!("  {c:<10} {about}"));
                }
                r.dim("  !command   run a command here and share its output with the model");
            }
            "/new" | "/clear" => {
                if session::trust(&self.cwd).is_none() && ask_trust(&self.cwd).is_none() {
                    return Flow::Go;
                }
                match session::create(Some(&self.cwd), true, &Map::new(), true) {
                    Ok(d) => self.switch_to(d),
                    Err(e) => self.renderer.lock().unwrap().error(&e.to_string()),
                }
            }
            "/resume" => {
                if let Some(d) = pick_session(&self.cwd, Some(arg).filter(|a| !a.is_empty()), false) {
                    self.switch_to(d);
                }
            }
            "/fork" | "/branch" => match session::fork(&self.dir) {
                Ok(d) => {
                    self.say(&format!("Forked into {}.", d.file_name().unwrap().to_string_lossy()));
                    self.switch_to(d);
                }
                Err(e) => self.renderer.lock().unwrap().error(&e),
            },
            "/rename" => {
                if arg.is_empty() {
                    self.say("Give the title after /rename.");
                } else if let Err(e) = session::set_title(&self.dir, arg) {
                    self.renderer.lock().unwrap().error(&e.to_string());
                } else {
                    self.say(&format!("Renamed to {arg}."));
                }
            }
            "/status" | "/usage" => {
                let auth = self.agent.meta.get("auth").and_then(Value::as_str).unwrap_or("not used yet").to_string();
                let lines = [
                    render::status_text(&self.agent),
                    format!(
                        "provider {} · api {} · credential {auth}",
                        self.agent.provider.name(),
                        self.agent.cfg.get("api_base").and_then(Value::as_str).unwrap_or("")
                    ),
                    format!("session {}", self.dir.display()),
                ];
                for l in lines {
                    self.say(&l);
                }
            }
            "/model" => self.set_model(arg),
            "/effort" => {
                let levels = ["none", "low", "medium", "high", "xhigh", "max"];
                if !levels.contains(&arg) {
                    let now = self.agent.cfg.get("reasoning_effort").and_then(Value::as_str).unwrap_or("").to_string();
                    self.say(&format!("Effort is {now}. Choose one of: {}.", levels.join(", ")));
                } else {
                    self.agent.cfg.insert("reasoning_effort".into(), json!(arg));
                    self.save_config(&["reasoning_effort"]);
                    let _ = session::save_setting("reasoning_effort", json!(arg));
                    self.say(&format!("Reasoning effort: {arg}."));
                }
            }
            "/thinking" => {
                let mut r = self.renderer.lock().unwrap();
                if ["off", "titles", "full"].contains(&arg) {
                    r.thinking = arg.to_string();
                    r.dim(&format!("Reasoning summaries: {arg}."));
                } else {
                    let now = r.thinking.clone();
                    r.dim(&format!("Reasoning summaries: {now}. Choose off, titles or full."));
                }
            }
            "/context" => self.edit_context(),
            "/export" => {
                let target = if arg.is_empty() {
                    self.cwd.join(format!("{}.md", self.dir.file_name().unwrap().to_string_lossy()))
                } else {
                    self.cwd.join(arg)
                };
                match std::fs::write(&target, session::export_markdown(&self.dir, 60)) {
                    Ok(()) => self.say(&format!("Exported to {}", target.display())),
                    Err(e) => self.renderer.lock().unwrap().error(&e.to_string()),
                }
            }
            "/skills" => {
                let found = session::skills(&self.cwd, self.trusted());
                if found.is_empty() {
                    self.say("No skills.");
                }
                for s in found {
                    self.say(&format!("{}  {}", s.name, s.description));
                }
            }
            _ => self.say(&format!("Unknown command {name}; /help lists them.")),
        }
        Flow::Go
    }

    fn set_model(&mut self, arg: &str) {
        if arg.is_empty() {
            let mut r = self.renderer.lock().unwrap();
            r.dim(&format!("Model: {} ({}). Switch with /model NAME.", self.agent.model(), self.agent.provider.name()));
            return;
        }
        let model = arg.to_string();
        // With a gateway the model's name picks the API; otherwise the session stays on its own API.
        let target = match session::gateway() {
            Some(gw) => session::gateway_route(&model, &gw),
            None => Map::new(),
        };
        let provider = target.get("provider").and_then(Value::as_str).unwrap_or(self.agent.provider.name()).to_string();
        let mut settings = session::model_changes(&self.agent.cfg, &model);
        settings.extend(target.into_iter().filter(|(k, _)| k != "provider"));
        if provider != self.agent.provider.name() {
            if let Err(e) = self.agent.switch_api(&model, &provider, settings) {
                self.renderer.lock().unwrap().error(&e);
                return;
            }
        } else {
            self.agent.cfg.insert("model".into(), json!(model));
            self.agent.cfg.extend(settings);
        }
        self.save_config(&[
            "model",
            "provider",
            "api_base",
            "context_window",
            "reasoning_effort",
            "api_key_env",
            "auth",
        ]);
        // the default of new sessions changes only when they use the same API
        let settings = session::load_settings();
        if settings.get("provider").and_then(Value::as_str).unwrap_or(RESPONSES) == self.agent.provider.name() {
            let _ = session::save_setting("model", json!(model));
        }
        self.say(&format!("Model: {model}."));
    }

    /// /context: the model's editable transcript in $EDITOR; the edit is adopted before the next call.
    fn edit_context(&mut self) {
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
        let path = self.dir.join("transcript.json");
        let status = Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(&path).status();
        if let Err(e) = status {
            self.renderer.lock().unwrap().error(&format!("cannot start {editor}: {e}"));
            return;
        }
        self.agent.load_transcript_if_edited("between turns");
    }
}

enum Flow {
    Go,
    Quit,
}

#[cfg(test)]
mod tests {
    use rustyline::history::History;

    /// The REPL keeps its input history in $FREEHAND_HOME/history.txt: loading and saving it must work (it panicked
    /// with "not implemented" when rustyline was built without its file history feature).
    #[test]
    fn input_history_round_trips_through_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.txt");
        let mut ed = rustyline::DefaultEditor::new().unwrap();
        assert!(ed.load_history(&path).is_err()); // no file yet
        ed.add_history_entry("hello").unwrap();
        ed.save_history(&path).unwrap();
        let mut again = rustyline::DefaultEditor::new().unwrap();
        again.load_history(&path).unwrap();
        assert_eq!(again.history().len(), 1);
    }
}
