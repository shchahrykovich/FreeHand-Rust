//! Questions from the model (the tool `request_user_input`). They belong to the interface that can collect answers:
//! a late answer is a user message, not a second tool result.

use crate::pyjson;
use crate::runtime::agent::{Shared, TurnError, UserInput};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// The tool's name in calls and in the journal.
pub const TOOL: &str = "request_user_input";

/// The tool as the model sees it, the same as `questions.SPEC` in Python.
pub fn spec() -> Value {
    json!({
        "type": "function",
        "name": TOOL,
        "description": concat!(
            "Ask the person one to three questions. By default this returns immediately; continue independent work. ",
            "Any reply arrives as a new user message with the request ID. Set wait to true if blocked: the tool then ",
            "returns the answers instead. Options are suggestions; free text is always available. Silence is not ",
            "consent.",
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "wait": {"type": "boolean",
                         "description": "Wait for the answers instead of continuing. Default false."},
                "questions": {
                    "type": "array", "minItems": 1, "maxItems": 3,
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": {"type": "string", "description": "The complete question."},
                            "options": {"type": "array", "items": {"type": "string"}, "maxItems": 6},
                        },
                        "required": ["title"], "additionalProperties": false,
                    },
                },
            },
            "required": ["questions"], "additionalProperties": false,
        },
    })
}

/// Text for one line: neither control or format characters nor a separator other than the space, as Python's
/// `str.isprintable`.
fn printable(text: &str) -> bool {
    static OTHER: OnceLock<Regex> = OnceLock::new();
    !OTHER.get_or_init(|| Regex::new(r"[\p{C}\p{Z}--\x20]").unwrap()).is_match(text)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub title: String,
    pub options: Vec<String>,
}

/// The questions of a call and whether it waits, or what is wrong with it (the words of the Python code).
fn parse(args: &Value) -> Result<(Vec<Question>, bool), &'static str> {
    let known = |m: &Map<String, Value>, keys: &[&str]| m.keys().all(|k| keys.contains(&k.as_str()));
    let wait = match args.get("wait") {
        None => Some(false),
        Some(w) => w.as_bool(),
    };
    let (Some(wait), true) = (wait, args.as_object().is_some_and(|m| known(m, &["questions", "wait"]))) else {
        return Err("expected questions and an optional boolean wait");
    };
    let asked = args.get("questions").and_then(Value::as_array).filter(|q| (1..=3).contains(&q.len()));
    let mut questions = vec![];
    for q in asked.ok_or("provide one to three questions")? {
        let q = q
            .as_object()
            .filter(|m| known(m, &["title", "options"]))
            .ok_or("each question needs a title and optional options")?;
        let none = json!([]);
        let options = q
            .get("options")
            .unwrap_or(&none)
            .as_array()
            .filter(|o| o.len() <= 6)
            .ok_or("provide at most six options per question")?;
        let line = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty() && t.chars().count() <= 500 && printable(t))
                .map(str::to_string)
                .ok_or("use non-empty, single-line questions and options up to 500 characters each")
        };
        let title = line(q.get("title"))?;
        questions.push(Question { title, options: options.iter().map(|o| line(Some(o))).collect::<Result<_, _>>()? });
    }
    Ok((questions, wait))
}

/// What a call's result says to the person: (status, text). An empty status is an error.
pub fn receipt(result: &str) -> (&'static str, String) {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(result) else { return ("", result.to_string()) };
    match data.get("status").and_then(Value::as_str) {
        Some("pending") => ("Asked", "Sent to the conversation".into()),
        Some("skipped") => ("Skipped", "Skipped".into()),
        _ => {
            let said = |a: &Value, k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let answers = data.get("answers").and_then(Value::as_array).cloned().unwrap_or_default();
            let lines: Vec<String> =
                answers.iter().map(|a| format!("{} → {}", said(a, "question"), said(a, "answer"))).collect();
            ("Answered", lines.join("\n"))
        }
    }
}

/// The titles of a call's questions, on one line.
pub fn titles(args: &Value) -> String {
    match args.get("questions").and_then(Value::as_array) {
        Some(q) => {
            let titles: Vec<&str> =
                q.iter().map(|q| q.get("title").and_then(Value::as_str).unwrap_or_default()).collect();
            titles.join(" · ")
        }
        None => "Question".into(),
    }
}

/// One call of the tool that has no answer yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: String,
    /// The model waits for the answer.
    pub wait: bool,
    pub questions: Vec<Question>,
}

#[derive(Default)]
struct State {
    pending: Vec<Request>,
    /// The answer to the call that waits.
    ready: Option<Value>,
}

type Changed = Arc<dyn Fn() + Send + Sync>;

/// The questions of one conversation, shared by its worker thread, which asks, and the interface, which answers.
#[derive(Default)]
pub struct Questions {
    state: Mutex<State>,
    answered: Condvar,
    changed: Mutex<Option<Changed>>,
}

impl Questions {
    /// Call this when a question comes or goes.
    pub fn on_change(&self, changed: Changed) {
        *self.changed.lock().unwrap() = Some(changed);
    }

    fn notify(&self) {
        let changed = self.changed.lock().unwrap().clone();
        if let Some(f) = changed {
            f();
        }
    }

    /// The open requests, those the model waits for first.
    pub fn pending(&self) -> Vec<Request> {
        let mut all = self.state.lock().unwrap().pending.clone();
        all.sort_by_key(|q| !q.wait);
        all
    }

    /// Answer a request, or skip it (None). When the model does not wait for it, the request and the message that
    /// carries the answer are returned, to be sent to the model.
    pub fn answer(&self, id: &str, answers: Option<&[String]>) -> Result<Option<(Request, String)>, String> {
        let mut state = self.state.lock().unwrap();
        let at = state.pending.iter().position(|q| q.id == id).ok_or("This question is no longer pending.")?;
        let asked = &state.pending[at].questions;
        if answers.is_some_and(|a| a.len() != asked.len() || a.iter().any(|a| a.trim().is_empty())) {
            return Err("Answer each question before submitting.".into());
        }
        let request = state.pending.remove(at);
        let pairs: Option<Vec<(&str, &str)>> = answers
            .map(|a| request.questions.iter().map(|q| q.title.as_str()).zip(a.iter().map(|a| a.trim())).collect());
        let reply = if request.wait {
            let status = if pairs.is_some() { "answered" } else { "skipped" };
            let mut result = json!({"status": status, "request_id": id});
            if let Some(pairs) = &pairs {
                result["answers"] = pairs.iter().map(|(q, a)| json!({"question": q, "answer": a})).collect();
            }
            state.ready = Some(result);
            self.answered.notify_all();
            None
        } else {
            let mut lines = vec![format!("Reply to {id}:")];
            match &pairs {
                None => lines.push("Skipped.".into()),
                Some(pairs) => lines.extend(pairs.iter().flat_map(|(q, a)| [q.to_string(), a.to_string()])),
            }
            Some(lines.join("\n"))
        };
        drop(pairs);
        drop(state);
        self.notify();
        Ok(reply.map(|text| (request, text)))
    }

    /// Ask again: the answer could not be sent.
    pub fn restore(&self, request: Request) {
        self.state.lock().unwrap().pending.push(request);
        self.notify();
    }

    /// The turn was stopped: its questions are dismissed.
    pub fn clear(&self) {
        self.state.lock().unwrap().pending.clear();
        self.notify();
    }
}

impl UserInput for Questions {
    fn spec(&self) -> Value {
        spec()
    }

    fn call(&self, args: &Value, shared: &Shared) -> Result<String, TurnError> {
        let (questions, wait) = parse(args).map_err(|e| TurnError::Io(format!("ValueError: {e}")))?;
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let mut state = self.state.lock().unwrap();
        // Looked at under the lock: a stop sets the flag first and then clears, so no question can outlive it.
        if shared.is_cancelled() {
            return Err(TurnError::Cancelled);
        }
        if wait {
            state.ready = None;
        }
        state.pending.push(Request { id: id.clone(), wait, questions });
        drop(state);
        self.notify();
        if !wait {
            return Ok(pyjson::dumps(&json!({"status": "pending", "request_id": id})));
        }
        // Tools run in order, so only one call can wait.
        let mut state = self.state.lock().unwrap();
        loop {
            if shared.is_cancelled() {
                return Err(TurnError::Cancelled);
            }
            if let Some(result) = state.ready.take() {
                return Ok(pyjson::to_string(&result, pyjson::UNICODE));
            }
            state = self.answered.wait_timeout(state, Duration::from_millis(100)).unwrap().0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_that_cannot_be_asked_are_refused_in_the_words_of_the_python_code() {
        let long = "x".repeat(501);
        for (args, error) in [
            (json!({"questions": [{"title": "A?"}], "wait": "false"}), "boolean wait"),
            (json!({"questions": [{"title": "A?"}], "wait": null}), "boolean wait"),
            (json!({"questions": [{"title": "A?"}], "more": 1}), "boolean wait"),
            (json!({"wait": true}), "one to three"),
            (json!({"questions": []}), "one to three"),
            (json!({"questions": [1, 2, 3, 4]}), "one to three"),
            (json!({"questions": ["A?"]}), "needs a title"),
            (json!({"questions": [{"title": "A?", "id": 1}]}), "needs a title"),
            (json!({"questions": [{"title": "A?", "options": ["1", "2", "3", "4", "5", "6", "7"]}]}), "six options"),
            (json!({"questions": [{"title": "A?", "options": null}]}), "six options"),
            (json!({"questions": [{"options": []}]}), "non-empty"),
            (json!({"questions": [{"title": " "}]}), "non-empty"),
            (json!({"questions": [{"title": "A\nB"}]}), "non-empty"),
            (json!({"questions": [{"title": "A\u{200b}B"}]}), "non-empty"),
            (json!({"questions": [{"title": "A\u{a0}B"}]}), "non-empty"),
            (json!({"questions": [{"title": long}]}), "non-empty"),
            (json!({"questions": [{"title": "A?", "options": ["ok", 3]}]}), "non-empty"),
        ] {
            assert!(parse(&args).unwrap_err().contains(error), "{args}");
        }
        let (questions, wait) =
            parse(&json!({"questions": [{"title": "Größe 是?", "options": ["é", "✓ 1"]}]})).unwrap();
        assert_eq!((questions[0].title.as_str(), questions[0].options.len(), wait), ("Größe 是?", 2, false));
    }

    #[test]
    fn receipts() {
        assert_eq!(receipt(r#"{"status": "pending", "request_id": "x"}"#).0, "Asked");
        assert_eq!(receipt(r#"{"status": "skipped", "request_id": "x"}"#).0, "Skipped");
        let answers = r#"{"status": "answered", "answers": [{"question": "A?", "answer": "1"},
            {"question": "B?", "answer": "2"}]}"#;
        assert_eq!(receipt(answers), ("Answered", "A? → 1\nB? → 2".to_string()));
        assert_eq!(receipt("it failed"), ("", "it failed".to_string()));
    }

    #[test]
    fn a_stopped_turn_can_ask_nothing_and_requests_that_wait_come_first() {
        let (q, shared) = (Questions::default(), Shared::default());
        let ask = json!({"questions": [{"title": "A?"}]});
        q.call(&ask, &shared).unwrap();
        let waiting = Request { id: "w".into(), wait: true, questions: vec![] };
        q.restore(waiting);
        assert_eq!(q.pending().iter().map(|r| r.wait).collect::<Vec<_>>(), [true, false]);
        q.clear();
        shared.cancel();
        assert!(matches!(q.call(&ask, &shared), Err(TurnError::Cancelled)));
        assert!(q.pending().is_empty());
    }
}
