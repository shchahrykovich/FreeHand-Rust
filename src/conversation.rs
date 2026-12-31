//! A session as a conversation for a window: the person's messages, the model's work between them (reasoning,
//! commands and their output, context edits) and its replies.
//!
//! The history comes from the session's journal, as the Markdown export reads it, so it includes what the model later
//! removed from its own context, but not what a rewind took back. A running turn is added event by event from the
//! agent's observer. Nothing here draws: the window (src/gui) shows a `Conversation`, and the tests check it without a
//! window.

use crate::questions;
use crate::render::{compaction_note, edit_note, viewed_note};
use crate::session;
use crate::util::truthy;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// Lines of a command's output kept for display; the full output stays in log/outputs/.
pub const OUTPUT_LINES: usize = 400;

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// A message from the person. `queued`: sent while the model worked. `shared`: output of a command they ran. `at`:
    /// when it was sent, in seconds since the epoch, where that is known.
    User { text: String, queued: bool, shared: bool, at: Option<f64> },
    /// What the model did between two messages.
    Work(Work),
    /// Text from the model: its reply, or what it said between commands.
    Reply(String),
    /// A line from the harness: an interruption or an error.
    Note { text: String, error: bool },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Work {
    pub steps: Vec<Step>,
    /// Seconds since the epoch of the start, and of the end once the model has replied.
    pub started: f64,
    pub ended: Option<f64>,
}

impl Work {
    /// "Worked for 22s", "Worked for 3m 5s"; "Working" while it runs.
    pub fn label(&self, now: f64) -> String {
        let secs = (self.ended.unwrap_or(now) - self.started).max(0.0).round() as i64;
        let time = if secs < 60 { format!("{secs}s") } else { format!("{}m {}s", secs / 60, secs % 60) };
        if self.ended.is_some() {
            format!("Worked for {time}")
        } else {
            format!("Working · {time}")
        }
    }

    /// The work is over: what has no result was stopped.
    fn stop_steps(&mut self) {
        for step in &mut self.steps {
            if let Step::Command { status: st @ None, .. } | Step::Question { status: st @ None, .. } = step {
                *st = Some("stopped".into());
            }
        }
    }

    pub fn commands(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Command { .. })).count()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// A reasoning summary: its "**Title**" and the paragraph after it.
    Thought { title: String, body: String },
    /// A bash call. `status` is "exit 0, 0.4s" once it returned, None while it runs.
    Command { description: String, command: String, output: String, status: Option<String> },
    /// Questions to the person. `status` is "Asked", "Answered" or "Skipped" once the call returned, "" when it
    /// failed, None while the model waits.
    Question { title: String, answer: String, status: Option<String> },
    /// A context edit, a retry or a compaction, as one line.
    Event { text: String, warn: bool },
}

impl Step {
    /// The description of a tool that runs now; empty when it has none.
    fn running(&self) -> Option<&str> {
        match self {
            Step::Command { description, status: None, .. } => Some(description),
            Step::Question { status: None, .. } => Some(""),
            _ => None,
        }
    }
}

/// What the model is at while no tool runs.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Phase {
    #[default]
    Thinking,
    Writing,
    /// Until the first sign of an answer, not only until the new request has begun.
    Retrying,
}

fn tool_step(args: &Value) -> Step {
    Step::Command {
        description: s(args, "description")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect(),
        command: s(args, "command").to_string(),
        output: String::new(),
        status: None,
    }
}

/// Split a reasoning summary into its title and body: "**Title**\n\nbody".
pub fn split_thought(text: &str) -> (String, String) {
    let text = text.trim();
    match text.strip_prefix("**").and_then(|r| r.split_once("**")) {
        Some((t, rest)) => (t.trim().to_string(), rest.trim().to_string()),
        None => {
            let first: String = text.lines().next().unwrap_or("").chars().take(100).collect();
            let body = text[first.len().min(text.len())..].trim().to_string();
            (first, body)
        }
    }
}

/// A tool result as the runtime returns it, "output…\n[exit 0, 0.4s]", split into the output and "exit 0, 0.4s".
pub fn split_result(result: &str) -> (String, String) {
    let trimmed = result.trim_end_matches('\n');
    match trimmed.rsplit_once('\n') {
        Some((body, last)) if last.starts_with('[') && last.ends_with(']') => {
            (body.to_string(), last[1..last.len() - 1].to_string())
        }
        None if trimmed.starts_with('[') && trimmed.ends_with(']') => {
            (String::new(), trimmed[1..trimmed.len() - 1].to_string())
        }
        _ => (trimmed.to_string(), String::new()),
    }
}

fn clip_lines(text: &str, limit: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= limit {
        return text.to_string();
    }
    let half = limit / 2;
    let mut out = lines[..half].join("\n");
    out += &format!("\n… {} lines …\n", lines.len() - limit);
    out += &lines[lines.len() - half..].join("\n");
    out
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn edit_text(ev: &Value, before: &str, after: &str) -> String {
    if let Some(v) = ev.get("viewed").and_then(Value::as_array).filter(|v| !v.is_empty()) {
        return format!("The model viewed {}", viewed_note(v));
    }
    let who = if s(ev, "when") == "between turns" { "You edited" } else { "The model edited" };
    let mut e = ev.clone();
    if e.get("before").is_none() {
        e["before"] = ev.get(before).cloned().unwrap_or(Value::Null);
        e["after"] = ev.get(after).cloned().unwrap_or(Value::Null);
    }
    format!("{who} the context: {}", edit_note(&e))
}

#[derive(Debug, Clone, Default)]
pub struct Conversation {
    pub entries: Vec<Entry>,
    /// The model is streaming text into the last entry, a Reply.
    replying: bool,
    /// Reasoning summary text that has not ended yet.
    thinking: String,
    /// The questions of each request that went on without waiting. A later call that waits for one names only its id.
    asked: HashMap<String, String>,
    /// The running turn streamed reply text (a reply sent whole is added when the turn ends).
    streamed: bool,
    phase: Phase,
}

impl Conversation {
    /// The session's history from log/journal.jsonl (and task.md for a session started with a task).
    pub fn load(dir: &Path) -> Conversation {
        let mut c = Conversation::default();
        let journal = session::journal(dir);
        let has_user = journal.iter().any(|ev| s(ev, "kind") == "user");
        if !has_user {
            if let Ok(task) = std::fs::read_to_string(dir.join("task.md")) {
                if !task.trim().is_empty() {
                    c.entries.push(Entry::User {
                        text: session::user_text(&task),
                        queued: false,
                        shared: false,
                        at: None,
                    });
                }
            }
        }
        let mut turn_start: Option<f64> = None;
        for ev in session::after_rewinds(journal) {
            let ts = ev.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
            match s(&ev, "kind") {
                "user" => {
                    c.end_work(ts);
                    let shared = truthy(ev.get("context_only"));
                    let text = if shared { s(&ev, "text").to_string() } else { session::user_text(s(&ev, "text")) };
                    let at = ev.get("ts").and_then(Value::as_f64);
                    c.entries.push(Entry::User { text, queued: truthy(ev.get("queued")), shared, at });
                    turn_start = Some(ts);
                }
                "reasoning" => {
                    let (title, body) = split_thought(s(&ev, "text"));
                    c.work(turn_start.take().unwrap_or(ts)).steps.push(Step::Thought { title, body });
                }
                "assistant" if !s(&ev, "text").is_empty() => {
                    c.end_work(ts);
                    c.entries.push(Entry::Reply(s(&ev, "text").to_string()));
                    turn_start = Some(ts);
                }
                "tool_call" => {
                    let args: Value = serde_json::from_str(s(&ev, "args")).unwrap_or(Value::Null);
                    let step = c.tool_step(s(&ev, "tool"), &args);
                    c.work(turn_start.take().unwrap_or(ts)).steps.push(step);
                }
                "tool_result" if s(&ev, "tool") == questions::TOOL => c.finish_question(s(&ev, "result")),
                "tool_error" if s(&ev, "tool") == questions::TOOL => c.finish_question(s(&ev, "error")),
                "tool_result" => {
                    let output = std::fs::read(s(&ev, "output"))
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .map(|t| t.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default())
                        .unwrap_or_default();
                    let num = |k: &str| ev.get(k).map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                    let status = if truthy(ev.get("killed")) {
                        "killed (timeout)".to_string()
                    } else {
                        format!("exit {}, {}s", num("exit_code"), num("duration_s"))
                    };
                    c.finish_command(&output, status);
                }
                "transcript_edit" => {
                    let text = edit_text(&ev, "items_before", "items_after");
                    c.work(turn_start.take().unwrap_or(ts)).steps.push(Step::Event { text, warn: false });
                }
                "compaction" => {
                    let text = compaction_note(&ev);
                    c.work(turn_start.take().unwrap_or(ts)).steps.push(Step::Event { text, warn: false });
                }
                "interrupt" => {
                    c.end_work(ts);
                    c.entries.push(Entry::Note { text: "Interrupted".into(), error: false });
                }
                "turn_resume" => {
                    c.resumed();
                    turn_start = Some(ts);
                }
                "turn_end" | "finish" => {
                    c.end_work(ts);
                    let status = s(&ev, "status");
                    if !["replied", "done", "interrupted", "cancelled"].contains(&status) && !status.is_empty() {
                        let summary = s(&ev, "summary");
                        let text = if status == "error" { summary.to_string() } else { format!("{status}: {summary}") };
                        if !matches!(c.entries.last(), Some(Entry::Note { text: t, .. }) if *t == text) {
                            c.entries.push(Entry::Note { text, error: status == "error" });
                        }
                    }
                }
                _ => {}
            }
        }
        // a session that stopped mid-turn: the work has no end
        if let Some(Entry::Work(w)) = c.entries.last_mut() {
            if w.ended.is_none() {
                w.ended = w.started.into();
                w.stop_steps();
            }
        }
        c
    }

    /// The step of a tool call that has just started.
    fn tool_step(&self, name: &str, args: &Value) -> Step {
        if name == questions::TOOL {
            let title = self.asked.get(s(args, "request_id")).cloned().unwrap_or_else(|| questions::titles(args));
            return Step::Question { title, answer: String::new(), status: None };
        }
        tool_step(args)
    }

    /// The open work block, started now when the last entry is not one.
    fn work(&mut self, started: f64) -> &mut Work {
        if !matches!(self.entries.last(), Some(Entry::Work(w)) if w.ended.is_none()) {
            self.entries.push(Entry::Work(Work { steps: vec![], started, ended: None }));
        }
        match self.entries.last_mut() {
            Some(Entry::Work(w)) => w,
            _ => unreachable!(),
        }
    }

    fn end_work(&mut self, ts: f64) {
        self.replying = false;
        if let Some(Entry::Work(w)) = self.entries.last_mut() {
            if w.ended.is_none() {
                w.ended = Some(ts);
                w.stop_steps();
            }
        }
    }

    fn finish_question(&mut self, result: &str) {
        if let Some(Entry::Work(w)) = self.entries.last_mut() {
            for step in w.steps.iter_mut().rev() {
                if let Step::Question { title, answer, status: st @ None } = step {
                    if let Some(id) = questions::pending_id(result) {
                        self.asked.insert(id, title.clone());
                    }
                    let (status, text) = questions::receipt(result);
                    *answer = text;
                    *st = Some(status.into());
                    return;
                }
            }
        }
    }

    fn finish_command(&mut self, output: &str, status: String) {
        if let Some(Entry::Work(w)) = self.entries.last_mut() {
            for step in w.steps.iter_mut().rev() {
                if let Step::Command { output: o, status: st @ None, .. } = step {
                    *o = clip_lines(output.trim_end_matches('\n'), OUTPUT_LINES);
                    *st = Some(status);
                    return;
                }
            }
        }
    }

    fn end_thought(&mut self, now: f64) {
        let text = std::mem::take(&mut self.thinking);
        if !text.trim().is_empty() {
            let (title, body) = split_thought(&text);
            self.work(now).steps.push(Step::Thought { title, body });
        }
    }

    /// The person sent a message; the turn starts.
    pub fn sent(&mut self, text: &str, queued: bool) {
        let now = crate::util::now();
        self.end_work(now);
        self.entries.push(Entry::User { text: text.to_string(), queued, shared: false, at: Some(now) });
        self.streamed = false;
        self.phase = Phase::Thinking;
    }

    /// "Try again" was taken up: the failure it answers is over.
    fn resumed(&mut self) {
        if matches!(self.entries.last(), Some(Entry::Note { error: true, .. })) {
            self.entries.pop();
        }
        self.streamed = false;
        self.phase = Phase::Retrying;
    }

    /// The person ran a command and shared its output.
    pub fn shared(&mut self, text: &str) {
        let now = crate::util::now();
        self.end_work(now);
        self.entries.push(Entry::User { text: text.to_string(), queued: false, shared: true, at: Some(now) });
    }

    /// One event of the running turn, as the agent's observer reports it.
    pub fn apply(&mut self, kind: &str, data: &Value, now: f64) {
        match kind {
            "model_call" => {
                self.end_thought(now);
                self.replying = false;
                if self.phase != Phase::Retrying {
                    self.phase = Phase::Thinking;
                }
            }
            "stream" => {
                self.phase = match s(data, "event") {
                    "response.output_text.delta" => Phase::Writing,
                    _ => Phase::Thinking,
                };
                let delta = data.get("data").and_then(|d| d.get("delta")).and_then(Value::as_str).unwrap_or("");
                match s(data, "event") {
                    "response.output_text.delta" if !delta.is_empty() => {
                        self.end_thought(now);
                        if !self.replying {
                            self.end_work(now);
                            self.entries.push(Entry::Reply(String::new()));
                            self.replying = true;
                        }
                        self.streamed = true;
                        if let Some(Entry::Reply(t)) = self.entries.last_mut() {
                            t.push_str(delta);
                        }
                    }
                    "response.reasoning_summary_text.delta" => {
                        if self.thinking.is_empty() && !self.replying {
                            self.work(now); // show "Working" from the first reasoning on
                        }
                        self.thinking.push_str(delta)
                    }
                    "response.reasoning_summary_part.done" => self.end_thought(now),
                    "response.output_item.done" | "response.completed" => {
                        self.end_thought(now);
                        self.replying = false;
                    }
                    _ => {}
                }
            }
            "tool_start" => {
                self.end_thought(now);
                self.replying = false;
                self.phase = Phase::Thinking; // what follows once the tool has returned
                let step = self.tool_step(s(data, "name"), &data["args"]);
                self.work(now).steps.push(step);
            }
            "tool_end" => {
                let result = data.get("result").and_then(Value::as_str).unwrap_or("");
                if s(data, "name") == questions::TOOL {
                    return self.finish_question(result);
                }
                let (output, status) = split_result(result);
                self.finish_command(&output, status);
            }
            "retry" => {
                let text = format!(
                    "{}; retrying in {:.0}s",
                    s(data, "reason"),
                    data.get("wait_s").and_then(Value::as_f64).unwrap_or(0.0)
                );
                self.work(now).steps.push(Step::Event { text, warn: true });
                self.phase = Phase::Retrying;
            }
            "transcript_edit" => {
                let text = edit_text(data, "before", "after");
                self.work(now).steps.push(Step::Event { text, warn: false });
            }
            "compaction_start" => {
                self.work(now).steps.push(Step::Event { text: "Compacting the context…".into(), warn: false })
            }
            "compaction" => {
                let text = compaction_note(data);
                self.work(now).steps.push(Step::Event { text, warn: false });
            }
            "compaction_failed" => {
                let text = format!("The context was not compacted: {}", s(data, "error"));
                self.work(now).steps.push(Step::Event { text, warn: true });
            }
            "turn_resume" => self.resumed(),
            "delivered" => {
                self.end_work(now);
                self.phase = Phase::Thinking;
                let text = s(data, "text").to_string();
                self.entries.push(Entry::User { text, queued: true, shared: false, at: Some(now) });
            }
            _ => {}
        }
    }

    /// The turn ended: close the work, and show a reply that was not streamed, or what went wrong.
    pub fn finished(&mut self, status: &str, summary: &str, now: f64) {
        self.end_thought(now);
        self.end_work(now);
        match status {
            "replied" | "done" => {
                if !self.streamed && !summary.trim().is_empty() {
                    self.entries.push(Entry::Reply(summary.trim_end().to_string()));
                }
            }
            "interrupted" => self.entries.push(Entry::Note { text: summary.to_string(), error: false }),
            _ => self.entries.push(Entry::Note {
                text: if status == "error" { summary.to_string() } else { format!("{status}: {summary}") },
                error: status == "error",
            }),
        }
        self.streamed = false;
        self.phase = Phase::Thinking;
    }

    /// What the live line says: the description of the running tool, else whether the model thinks or writes.
    pub fn doing(&self) -> String {
        let running = match self.entries.last() {
            Some(Entry::Work(w)) if w.ended.is_none() => w.steps.iter().rev().find_map(Step::running),
            _ => None,
        };
        match (running, self.phase) {
            (Some(""), _) => "Working".into(),
            (Some(description), _) => description.into(),
            (_, Phase::Thinking) => "Thinking".into(),
            (_, Phase::Writing) => "Writing".into(),
            (_, Phase::Retrying) => "Retrying…".into(),
        }
    }

    /// The model's latest text.
    pub fn last_reply(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| if let Entry::Reply(t) = e { Some(t.as_str()) } else { None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn delta(event: &str, text: &str) -> Value {
        json!({"event": event, "data": {"delta": text}})
    }

    #[test]
    fn results_and_thoughts_are_split() {
        assert_eq!(split_result("hi\n[exit 0, 0.1s]"), ("hi".into(), "exit 0, 0.1s".into()));
        assert_eq!(split_result("[exit 1, 0.0s]"), ("".into(), "exit 1, 0.0s".into()));
        assert_eq!(split_result("no tail"), ("no tail".into(), "".into()));
        assert_eq!(split_thought("**Plan** read the tests"), ("Plan".into(), "read the tests".into()));
        assert_eq!(split_thought("Just text\nmore"), ("Just text".into(), "more".into()));
    }

    #[test]
    fn a_streamed_turn_becomes_work_then_a_reply() {
        let mut c = Conversation::default();
        c.sent("add a function", false);
        c.apply("model_call", &json!({"turn": 1}), 100.0);
        c.apply("stream", &delta("response.reasoning_summary_text.delta", "**Look** at the code"), 100.5);
        c.apply("stream", &delta("response.reasoning_summary_part.done", ""), 101.0);
        let args = json!({"command": "ls", "description": "List files"});
        c.apply("tool_start", &json!({"name": "bash", "args": args}), 101.0);
        c.apply("tool_end", &json!({"name": "bash", "args": args, "result": "a.py\nb.py\n[exit 0, 0.0s]"}), 102.0);
        c.apply("model_call", &json!({"turn": 2}), 102.0);
        c.apply("stream", &delta("response.output_text.delta", "Added "), 110.0);
        c.apply("stream", &delta("response.output_text.delta", "it."), 111.0);
        c.apply("stream", &json!({"event": "response.completed", "data": {}}), 111.0);
        c.finished("replied", "Added it.", 112.0);

        assert_eq!(c.entries.len(), 3);
        let Entry::User { text, queued: false, shared: false, at: Some(_) } = &c.entries[0] else { panic!() };
        assert_eq!(text, "add a function");
        let Entry::Work(w) = &c.entries[1] else { panic!("{:?}", c.entries[1]) };
        assert_eq!(w.steps[0], Step::Thought { title: "Look".into(), body: "at the code".into() });
        assert_eq!(
            w.steps[1],
            Step::Command {
                description: "List files".into(),
                command: "ls".into(),
                output: "a.py\nb.py".into(),
                status: Some("exit 0, 0.0s".into())
            }
        );
        assert_eq!(w.label(0.0), "Worked for 10s");
        assert_eq!(c.entries[2], Entry::Reply("Added it.".into()), "a streamed reply is not added twice");
    }

    #[test]
    fn the_live_line_says_what_the_model_is_at() {
        // Upstream #1285: thinking, writing, a running tool and a retry are told apart.
        let mut c = Conversation::default();
        c.sent("go", false);
        assert_eq!(c.doing(), "Thinking");
        c.apply("model_call", &json!({"turn": 1}), 1.0);
        c.apply("retry", &json!({"reason": "HTTP 500", "wait_s": 2.0}), 1.0);
        assert_eq!(c.doing(), "Retrying…");
        c.apply("stream", &delta("response.reasoning_summary_text.delta", "Look"), 2.0);
        assert_eq!(c.doing(), "Thinking", "the model answers again");
        c.apply("stream", &delta("response.output_text.delta", "I look."), 3.0);
        assert_eq!(c.doing(), "Writing");
        let start = |args: Value| json!({"name": "bash", "args": args});
        let long = format!("  List\n the  files {}", "x".repeat(200));
        c.apply("tool_start", &start(json!({"command": "ls", "description": long})), 4.0);
        assert!(c.doing().starts_with("List the files xxx") && c.doing().chars().count() == 120, "{}", c.doing());
        c.apply("tool_end", &json!({"name": "bash", "result": "[exit 0, 0.0s]"}), 5.0);
        assert_eq!(c.doing(), "Thinking", "a finished step does not own the line");
        c.apply("tool_start", &start(json!({"command": "ls"})), 6.0);
        assert_eq!(c.doing(), "Working");
        c.finished("error", "HTTP 500", 7.0);
        c.apply("turn_resume", &json!({}), 8.0);
        c.apply("model_call", &json!({"turn": 2}), 8.0);
        assert_eq!(c.doing(), "Retrying…", "a request that has begun is not an answer yet");
        c.apply("stream", &json!({"event": "response.created", "data": {}}), 9.0);
        assert_eq!(c.doing(), "Thinking");
    }

    #[test]
    fn a_reply_sent_whole_is_added_when_the_turn_ends() {
        let mut c = Conversation::default();
        c.sent("hi", false);
        c.apply("model_call", &json!({"turn": 1}), 1.0);
        c.finished("replied", "Hello.", 2.0);
        assert_eq!(c.entries.last(), Some(&Entry::Reply("Hello.".into())));
    }

    #[test]
    fn an_interrupted_command_is_marked_stopped() {
        let mut c = Conversation::default();
        c.sent("sleep", false);
        c.apply("tool_start", &json!({"name": "bash", "args": {"command": "sleep 30"}}), 1.0);
        c.finished("interrupted", "Interrupted", 2.0);
        let Entry::Work(w) = &c.entries[1] else { panic!() };
        assert!(matches!(&w.steps[0], Step::Command { status: Some(s), .. } if s == "stopped"));
        assert_eq!(c.entries[2], Entry::Note { text: "Interrupted".into(), error: false });
    }

    #[test]
    fn errors_and_queued_messages_are_shown() {
        let mut c = Conversation::default();
        c.sent("go", false);
        c.apply("retry", &json!({"reason": "HTTP 500", "wait_s": 2.0}), 1.0);
        c.apply("delivered", &json!({"text": "also this"}), 2.0);
        c.finished("error", "the key was rejected", 3.0);
        let Entry::Work(w) = &c.entries[1] else { panic!() };
        assert_eq!(w.steps[0], Step::Event { text: "HTTP 500; retrying in 2s".into(), warn: true });
        assert_eq!(c.entries[2], Entry::User { text: "also this".into(), queued: true, shared: false, at: Some(2.0) });
        assert_eq!(c.entries[3], Entry::Note { text: "the key was rejected".into(), error: true });
    }

    #[test]
    fn history_is_read_from_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir_all(d.join("log/outputs")).unwrap();
        std::fs::write(d.join("log/outputs/t001_c1.txt"), "$ ls\na.py\n").unwrap();
        let out = d.join("log/outputs/t001_c1.txt").to_string_lossy().into_owned();
        let lines = [
            json!({"ts": 10.0, "kind": "user", "text": "<context>\nx\n</context>\n\nlist files"}),
            json!({"ts": 11.0, "kind": "model_call"}),
            json!({"ts": 11.0, "kind": "reasoning", "text": "**Plan**\n\nlist them"}),
            json!({"ts": 11.5, "kind": "tool_call", "tool": "bash",
                   "args": "{\"command\": \"ls\", \"description\": \"List\"}"}),
            json!({"ts": 12.0, "kind": "tool_result", "tool": "bash", "exit_code": 0, "killed": false,
                   "duration_s": 0.0, "output": out}),
            json!({"ts": 20.0, "kind": "assistant", "text": "One file."}),
            json!({"ts": 20.0, "kind": "turn_end", "status": "replied", "summary": "One file."}),
            json!({"ts": 30.0, "kind": "user", "text": "$ make\nok", "context_only": true}),
            json!({"ts": 31.0, "kind": "user", "text": "thanks"}),
            json!({"ts": 32.0, "kind": "turn_end", "status": "error", "summary": "HTTP 401"}),
        ];
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(d.join("log/journal.jsonl"), text.join("\n") + "\n").unwrap();
        let c = Conversation::load(d);
        assert_eq!(
            c.entries[0],
            Entry::User { text: "list files".into(), queued: false, shared: false, at: Some(10.0) }
        );
        let Entry::Work(w) = &c.entries[1] else { panic!("{:?}", c.entries) };
        assert_eq!((w.started, w.ended), (10.0, Some(20.0)));
        assert_eq!(w.steps[0], Step::Thought { title: "Plan".into(), body: "list them".into() });
        assert!(matches!(&w.steps[1], Step::Command { output, status: Some(st), .. }
            if output == "a.py" && st == "exit 0, 0.0s"));
        assert_eq!(c.entries[2], Entry::Reply("One file.".into()));
        assert_eq!(
            c.entries[3],
            Entry::User { text: "$ make\nok".into(), queued: false, shared: true, at: Some(30.0) }
        );
        assert_eq!(c.entries[5], Entry::Note { text: "HTTP 401".into(), error: true });
    }

    #[test]
    fn history_leaves_out_what_a_rewind_took_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("log")).unwrap();
        let lines = [
            json!({"ts": 1.0, "kind": "user", "text": "first"}),
            json!({"ts": 2.0, "kind": "assistant", "text": "one"}),
            json!({"ts": 3.0, "kind": "user", "text": "discarded"}),
            json!({"ts": 4.0, "kind": "assistant", "text": "discarded answer"}),
            json!({"ts": 5.0, "kind": "rewind", "users": 1}),
            json!({"ts": 6.0, "kind": "user", "text": "second"}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.path().join("log/journal.jsonl"), text).unwrap();
        let user = |text: &str, at: f64| Entry::User { text: text.into(), queued: false, shared: false, at: Some(at) };
        let entries = Conversation::load(dir.path()).entries;
        assert_eq!(entries, [user("first", 1.0), Entry::Reply("one".into()), user("second", 6.0)]);
    }

    #[test]
    fn a_headless_session_starts_with_its_task() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("task.md"), "fix the bug\n").unwrap();
        let c = Conversation::load(dir.path());
        assert_eq!(c.entries, vec![Entry::User { text: "fix the bug".into(), queued: false, shared: false, at: None }]);
    }
}
