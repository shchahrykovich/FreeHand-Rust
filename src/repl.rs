//! The interactive session: the input box of `tui`, the conversation printed as it streams, Ctrl-C to stop a turn,
//! and the slash commands. Most of the Python Freehand's full-screen interface (rewind, file snapshots, themes) is not
//! ported; the commands below act on the same session files.

use crate::cli::{record_message, watch_interrupts, Cli};
use crate::render::{self, Renderer};
use crate::runtime::agent::{Agent, TurnError};
use crate::runtime::pricing;
use crate::session;
use crate::tui;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const HELP: &[(&str, &str)] = &[
    ("/new", "start a new session in this directory"),
    ("/resume", "switch to an earlier session (/resume ID)"),
    ("/fork", "copy this conversation into a new session and go on there (also /branch)"),
    ("/retry-compact", "retry a failed summary and continue the same request (may incur charges)"),
    ("/rename", "give this session a title"),
    ("/status", "model, credentials, context and cost of this session"),
    ("/model", "switch the model: pick from a list, or /model NAME"),
    ("/effort", "reasoning effort: none, low, medium, high, xhigh, max, or persistent on supported models"),
    ("/usage", "this session's tokens and cost"),
    ("/thinking", "show the model's reasoning summaries: off, titles or full"),
    ("/context", "open the model's editable transcript in $EDITOR"),
    ("/export", "save this session as Markdown (/export notes.md)"),
    ("/skills", "the skills a new session here is told about"),
    ("/help", "commands and keys"),
    ("/quit", "leave (Ctrl-D or Ctrl-C twice also work)"),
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
    let title = render::clean(title);
    format!("{title}  ({}, {} call{}{cost})", s.id(), s.turns, if s.turns != 1 { "s" } else { "" })
}

fn pick_session(cwd: &Path, wanted: Option<&str>, latest: bool) -> Option<PathBuf> {
    if let Some(w) = wanted.filter(|w| !w.is_empty()) {
        let mut matches = session::matching_sessions(w);
        match matches.len() {
            1 => return matches.pop(),
            0 => eprintln!("No single session matches '{w}'."),
            _ => eprintln!("'{w}' is ambiguous."),
        }
        return None;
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
    if d.is_none() && args.resume.as_deref().is_some_and(|id| !id.is_empty()) {
        return 2; // the welcome would hide the error, and the first message would go to an empty session
    }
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
        // model and effort apply to it, without becoming defaults
        let kept = overrides.into_iter().filter(|(k, _)| !bound.contains(&k.as_str())).collect();
        session::apply_run_overrides(&mut app.agent.cfg, kept);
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
    /// The models the picker offers, fetched once.
    models: Option<Vec<(String, String)>>,
}

impl Repl {
    pub fn open(dir: &Path, cwd: &Path) -> Result<Repl, String> {
        let mut agent = Agent::new(dir).map_err(|e| e.to_string())?;
        agent.log_to_stderr = false;
        agent.login_hint = "`freehand login` (in another terminal)".into();
        agent.start()?;
        session::apply_conversation_settings(&mut agent);
        let renderer = Arc::new(Mutex::new(Renderer::stdout()));
        let r2 = renderer.clone();
        agent.observer = Some(Box::new(move |k, v| r2.lock().unwrap().observe(k, v)));
        let fresh = agent.items.is_empty();
        Ok(Repl { dir: dir.to_path_buf(), cwd: cwd.to_path_buf(), agent, renderer, fresh, models: None })
    }

    fn say(&self, text: &str) {
        self.renderer.lock().unwrap().dim(text);
    }

    fn trusted(&self) -> bool {
        self.agent.cfg.get("project_instructions") != Some(&json!(false))
    }

    /// The logo with the name, the slogan, the model and the folder; then the resumed conversation's title and a
    /// missing credential.
    fn banner(&self) {
        let info = session::info(&self.dir);
        let title = info.as_ref().map(|i| i.title.clone()).filter(|t| !t.is_empty());
        let width = crossterm::terminal::size().map(|(w, _)| w as usize).unwrap_or(80);
        let room = tui::banner_room(width);
        let effort = self.agent.cfg.get("reasoning_effort").and_then(Value::as_str).unwrap_or("").to_string();
        let parts: Vec<String> = [self.agent.model(), effort].into_iter().filter(|p| !p.is_empty()).collect();
        let provider = self.agent.provider.name();
        let extra = if provider == crate::runtime::providers::RESPONSES { vec![] } else { vec![provider.to_string()] };
        let home = std::env::var("HOME").ok();
        let lines = [
            tui::about_line(&parts, &extra, room),
            tui::short_place(&self.cwd.to_string_lossy(), home.as_deref(), room),
        ];
        let version = format!("{} (Rust)", crate::runtime::agent::RUST_VERSION);
        let mut r = self.renderer.lock().unwrap();
        r.close_line();
        drop(r);
        let mut out = std::io::stdout();
        for row in tui::banner_rows(&version, &lines, width) {
            let _ = writeln!(out, "{row}");
        }
        let _ = writeln!(out);
        let _ = out.flush();
        if let Some(t) = title.filter(|_| !self.fresh) {
            self.say(&format!("Resumed: {t} · {} items", self.agent.items.len()));
        }
        if let Some(problem) = session::credentials_problem(&self.agent.cfg) {
            self.renderer.lock().unwrap().warn(&problem);
        }
    }

    pub fn run(&mut self, first: Option<String>) -> i32 {
        if std::io::stdout().is_terminal() {
            // start on a clean page, as the Python Freehand: the shell commands before are gone, the welcome on top
            print!("\x1b[2J\x1b[3J\x1b[H");
        }
        self.banner();
        let history = crate::runtime::auth::home().join("history.txt");
        let saved = tui::load_history(&std::fs::read_to_string(&history).unwrap_or_default());
        let mut input = tui::Input::new(saved).with_commands(HELP);
        let mut pending = first;
        loop {
            let line = match pending.take() {
                Some(l) => l,
                None => match tui::read_line(&mut input, &render::footer(&self.agent)) {
                    Ok(tui::Read::Line(l)) => l,
                    Ok(tui::Read::Quit) => break,
                    Ok(tui::Read::Model) => {
                        self.choose_model();
                        continue;
                    }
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
        let _ = tui::write_history(&history, &input.history, 1000);
        0
    }

    /// Run one turn.
    pub fn send(&mut self, text: &str) {
        session::apply_conversation_settings(&mut self.agent);
        let at = self.agent.items.len();
        let mut body = text.to_string();
        if self.fresh {
            body = session::context_block(&self.cwd, 40000, self.trusted()) + &body;
            self.fresh = false;
        }
        record_message(&self.dir, at, text);
        self.turn(|agent| agent.submit(&body, vec![], true));
    }

    /// /retry-compact: after a failed summary, another one, and then the request it should have made room for. It adds
    /// no message.
    pub fn retry_compaction(&mut self, arg: &str) {
        self.agent.sync(); // another window may have gone on with the session
        if !arg.is_empty() || !self.agent.summary_can_be_retried() {
            self.say("No failed summary to retry. Use /retry-compact without arguments after a failed summary.");
            return;
        }
        session::apply_conversation_settings(&mut self.agent);
        let turn = self.agent.meta.get("turn").and_then(Value::as_i64).unwrap_or(0);
        self.turn(|agent| agent.resume(turn));
    }

    /// Run a turn and say how it ended.
    fn turn(&mut self, run: impl FnOnce(&mut Agent) -> Result<(String, String), TurnError>) {
        watch_interrupts(&self.agent.shared);
        let t0 = std::time::Instant::now();
        let result = run(&mut self.agent);
        self.renderer.lock().unwrap().close_line();
        match result {
            Ok((status, summary)) => {
                if status == "replied" || status == "done" {
                    self.renderer.lock().unwrap().finish_reply(&summary);
                } else {
                    let mut r = self.renderer.lock().unwrap();
                    if status == "error" {
                        r.error(&summary);
                    } else if status == "context_full" {
                        r.error(&context_full(&summary, self.agent.summary_can_be_retried()));
                    } else {
                        r.warn(&format!("{status}: {summary}"));
                    }
                }
            }
            Err(TurnError::Cancelled) => {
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
        match self.agent.add_user_context(&shared) {
            Ok(()) => {}
            Err(TurnError::SessionBusy(_)) => self.renderer.lock().unwrap().warn(
                "The model is working on this session in another Freehand window or terminal; this output was not \
                shared.",
            ),
            Err(e) => self.renderer.lock().unwrap().error(&e.to_string()),
        }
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

    fn command(&mut self, text: &str) -> Flow {
        let (name, arg) = text.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((text, ""));
        match name {
            "/quit" | "/exit" | "/q" => return Flow::Quit,
            "/help" | "/?" => {
                let mut r = self.renderer.lock().unwrap();
                for (c, about) in HELP {
                    r.dim(&format!("  {c:<14} {about}"));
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
            "/retry-compact" => self.retry_compaction(arg),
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
            "/effort" => match crate::chat::set_effort(&mut self.agent, &self.dir, arg) {
                Ok(()) => self.say(&format!("Reasoning effort: {arg}.")),
                Err(e) => {
                    let now = self.agent.cfg.get("reasoning_effort").and_then(Value::as_str).unwrap_or("").to_string();
                    self.say(&format!("Effort is {now}. {e}"));
                }
            },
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

    /// The model picker: the provider's models, fetched the first time.
    fn choose_model(&mut self) {
        if self.models.is_none() {
            self.say("Listing the models…");
            match session_models(&self.agent) {
                Ok(list) => self.models = Some(list),
                Err(e) => {
                    self.renderer.lock().unwrap().error(&e);
                    self.say("Name the model instead: /model NAME.");
                    return;
                }
            }
        }
        let items = self.models.clone().unwrap_or_default();
        let prices = standard_prices(items.iter().map(|(slug, _)| slug.as_str()), &session::models_cache());
        let mut picker = tui::Picker::new("Switch model", items, &self.agent.model())
            .with_hints(prices, "Standard USD / 1M tokens · read/write = cache");
        match tui::pick(&mut picker) {
            Ok(Some(model)) if model != self.agent.model() => self.set_model(&model),
            Ok(_) => {}
            Err(e) => self.renderer.lock().unwrap().error(&e.to_string()),
        }
    }

    fn set_model(&mut self, arg: &str) {
        if arg.is_empty() {
            self.choose_model();
            return;
        }
        if let Err(e) = crate::chat::switch_model(&mut self.agent, &self.dir, arg) {
            self.renderer.lock().unwrap().error(&e);
            return;
        }
        let model = arg;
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

/// A turn that ended because the context is full, and what the person can do.
fn context_full(summary: &str, retry: bool) -> String {
    let hint = if retry {
        "Use /retry-compact to retry summarizing and continue here without resending your message. This may incur \
         charges."
    } else {
        "This request still needs more space. Try a smaller attachment or a shorter selection."
    };
    format!("{summary}. {hint}")
}

/// Python's `f"{x:.6g}"`, for an amount that is not negative.
fn six_digits(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let short = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { s }.to_string();
    let text = format!("{x:.5e}");
    let (digits, power) = text.split_once('e').expect("an exponent");
    let power: i32 = power.parse().expect("a number");
    if (-4..6).contains(&power) {
        short(&format!("{x:.*}", (5 - power) as usize))
    } else {
        format!("{}e{}{:02}", short(digits), if power < 0 { '-' } else { '+' }, power.abs())
    }
}

/// The prices the model picker shows, for the models that have any: reference prices, not a connection's negotiated
/// rate. A rate that is not known is a dash, which is not the same as one of zero. `cache` is models.json, read once
/// for the whole list.
fn standard_prices<'a>(models: impl Iterator<Item = &'a str>, cache: &Map<String, Value>) -> HashMap<String, String> {
    let amount = |rate: &Value, key: &str| match rate.get(key).and_then(Value::as_f64) {
        Some(v) if (0.0..1e300).contains(&v) => format!("${}", six_digits(v * 1e6)),
        _ => "—".to_string(),
    };
    let synced = |model: &str| pricing::catalog_pricing(model, cache.get("models")?.as_object()?);
    let hint = |model: &str| {
        let rate = pricing::lookup(&pricing::base_model(model))
            .or_else(|| synced(model))
            .filter(|r| r.as_object().is_some_and(|r| !r.is_empty()))?;
        let [inp, read, write, out] = ["input", "cached_input", "cache_write", "output"].map(|key| amount(rate, key));
        Some((model.to_string(), format!("in {inp}  read {read}  write {write}  out {out}")))
    };
    models.filter_map(hint).collect()
}

/// The models of the session's own API, asked with the credential its calls use: (slug, display name).
fn session_models(agent: &Agent) -> Result<Vec<(String, String)>, String> {
    let name = agent.provider.name();
    let default_base = crate::runtime::providers::defaults(name).0;
    let base = agent.cfg.get("api_base").and_then(Value::as_str).filter(|b| !b.is_empty()).unwrap_or(default_base);
    let token = agent.credentials(false).map_err(|e| e.to_string())?.0;
    if token.is_none() && base.trim_end_matches('/') == default_base.trim_end_matches('/') {
        return Err(session::credentials_problem(&agent.cfg).unwrap_or_else(|| "No credential.".into()));
    }
    let list = crate::cli::fetch_models(name, &token.unwrap_or_default(), base)
        .map_err(|e| format!("Could not list the models at {base}: {e}"))?;
    Ok(list.into_iter().map(|(slug, n, _)| (slug, n)).collect())
}

enum Flow {
    Go,
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_prices_keep_zero_separate_from_missing() {
        let cache = json!({"models": {
            "atlas": {"pricing": {"input": 2e-6, "cached_input": 0, "output": 1e-5}},
            "odd": {"pricing": {"input": "2", "cached_input": -1.0, "cache_write": true, "output": 1e300}},
            "empty": {"pricing": {}}, "bare": {"context_window": 1000},
            "claude-opus-5-5": {"pricing": {"input": 1.0}}}});
        let models = ["atlas", "gw/atlas", "gw-prod-atlas", "odd", "empty", "bare", "unknown", "gw/claude-opus-5-5"];
        let prices = standard_prices(models.into_iter(), cache.as_object().unwrap());
        assert_eq!(prices["atlas"], "in $2  read $0  write —  out $10");
        assert_eq!(prices["gw/atlas"], prices["atlas"]);
        assert_eq!(prices["gw-prod-atlas"], prices["atlas"]); // upstream 8b7d30c
        assert_eq!(prices["odd"], "in —  read —  write —  out —");
        // the built-in table goes before the synced catalog, as in the cost of a turn
        assert_eq!(prices["gw/claude-opus-5-5"], "in $4  read $0.2  write $5  out $20");
        assert_eq!(prices.len(), 5);
        assert!(standard_prices(["atlas"].into_iter(), &Map::new()).is_empty());
    }

    #[test]
    fn a_full_context_offers_another_summary_only_after_a_failed_one() {
        assert!(
            context_full("the context is full", true).starts_with("the context is full. Use /retry-compact to retry")
        );
        assert!(!context_full("the context is full", false).contains("/retry-compact"));
    }

    #[test]
    fn six_digits_are_those_of_python() {
        let cases = [(0.0, "0"), (0.022, "0.022"), (20.0, "20"), (0.1 + 0.2, "0.3"), (1234567.0, "1.23457e+06")];
        for (x, text) in cases.into_iter().chain([(0.00001, "1e-05"), (999999.9, "1e+06"), (123456.0, "123456")]) {
            assert_eq!(six_digits(x), text);
        }
    }
}
