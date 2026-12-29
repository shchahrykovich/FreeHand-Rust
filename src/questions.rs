//! Questions from the model (the tool `request_user_input`). They belong to the interface that can collect answers:
//! a late answer is a user message, not a second tool result.

use crate::pyjson;
use crate::runtime::agent::{Shared, TurnError, UserInput};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// The tool's name in calls and in the journal.
pub const TOOL: &str = "request_user_input";

/// The tool as the model sees it, the same as `questions.SPEC` in Python.
pub fn spec() -> Value {
    json!({
        "type": "function",
        "name": TOOL,
        // Responses may otherwise require request_id even when asking a new question.
        "strict": false,
        "description": concat!(
            "Ask the user only when missing information, preferences, or genuine ambiguity cannot be resolved ",
            "by exploration and would materially affect the outcome. Prefer reasonable assumptions over routine ",
            "confirmation. Send one to three short, self-contained questions together; each accepts one option ",
            "or free text. Set wait=true to wait for the reply now, or leave wait=false (default) to get a ",
            "request_id and keep working on independent steps while replies arrive as user messages. If you ",
            "later need an answer from a pending request, pass only request_id and wait=true instead of asking ",
            "again. Unanswered requests without a draft expire when you finish the turn. While questions are ",
            "pending, use append=true only for new, independent questions.",
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "wait": {"type": "boolean",
                         "description": "Wait for the answers instead of continuing. Default false."},
                "request_id": {
                    "type": "string",
                    "description": concat!(
                        "Pending request ID from an earlier wait=false call. ",
                        "Pass with wait=true and omit questions and append.",
                    ),
                },
                "append": {"type": "boolean",
                           "description": "Ask a separate group without replacing pending questions."},
                "questions": {
                    "type": "array", "minItems": 1, "maxItems": 3,
                    "description": concat!(
                        "Present independent questions together in display order. ",
                        "Do not combine separate facts or decisions to ask fewer questions.",
                    ),
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": {
                                "type": "string",
                                "description": concat!(
                                    "One clear, concise question about a single fact or decision. ",
                                    "Include the context needed to answer it.",
                                ),
                            },
                            "options": {
                                "type": "array", "items": {"type": "string"}, "maxItems": 6,
                                "description": concat!(
                                    "Suggested single-select answers. Each must directly answer the question. ",
                                    "Keep choices concise, meaningful, and mutually exclusive. ",
                                    "Do not combine independent decisions or add assumptions. ",
                                    "Offer common answers when useful; omit options when free text alone is ",
                                    "more appropriate. Do not include Other or a free-text placeholder. ",
                                    "The UI provides free-text input automatically.",
                                ),
                            },
                        },
                        "required": ["title"], "additionalProperties": false,
                    },
                },
            },
            "additionalProperties": false,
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

#[derive(Debug, PartialEq)]
enum Call {
    /// Wait for a request that was made without waiting.
    WaitFor(String),
    Ask {
        questions: Vec<Question>,
        wait: bool,
        append: bool,
    },
}

/// What a call asks for, or what is wrong with it (the words of the Python code).
fn parse(args: &Value) -> Result<Call, &'static str> {
    if let Some(id) = args.get("request_id") {
        let id = id.as_str().filter(|id| !id.trim().is_empty() && printable(id));
        let alone = args.as_object().is_some_and(|m| m.len() == 2) && args.get("wait") == Some(&json!(true));
        return match id {
            Some(id) if alone => Ok(Call::WaitFor(id.into())),
            _ => Err("to wait for an existing request, provide only request_id and wait=true"),
        };
    }
    let known = |m: &Map<String, Value>, keys: &[&str]| m.keys().all(|k| keys.contains(&k.as_str()));
    let flag = |key: &str| args.get(key).map_or(Some(false), Value::as_bool);
    let only = args.as_object().is_some_and(|m| known(m, &["questions", "wait", "append"]));
    let (Some(wait), true) = (flag("wait"), only) else {
        return Err("expected questions and an optional boolean wait");
    };
    let append = flag("append").ok_or("append must be a boolean")?;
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
    Ok(Call::Ask { questions, wait, append })
}

/// What a call's result says to the person: (status, text). An empty status is an error.
pub fn receipt(result: &str) -> (&'static str, String) {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(result) else { return ("", result.to_string()) };
    match data.get("status").and_then(Value::as_str) {
        Some("pending") => ("Asked", "Sent to the conversation".into()),
        Some("already_pending") => ("Pending", "Questions already pending".into()),
        Some("not_pending") => ("Not pending", "No longer waiting for this request".into()),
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

/// The id of a request that went on without waiting, from the call's result.
pub fn pending_id(result: &str) -> Option<String> {
    let data: Value = serde_json::from_str(result).ok()?;
    let pending = data.get("status").and_then(Value::as_str) == Some("pending");
    data.get("request_id").and_then(Value::as_str).filter(|_| pending).map(str::to_string)
}

/// The message that carries a late answer ("Reply to <id>:", then each question over its answer) as pairs of a
/// question and its answer; one pair without a question when they were skipped. None for any other message.
pub fn late_answers(text: &str) -> Option<Vec<(&str, &str)>> {
    let (head, body) = text.split_once('\n')?;
    let id = head.strip_prefix("Reply to ")?.strip_suffix(':')?;
    if id.len() != 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if body == "Skipped." {
        return Some(vec![("", "Skipped")]);
    }
    let lines: Vec<&str> = body.split('\n').collect();
    // an answer of several lines, from another interface, is left as it was sent
    lines.len().is_multiple_of(2).then(|| lines.chunks(2).map(|pair| (pair[0], pair[1])).collect())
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
    /// The requests of this turn that do not wait, and whether the person has begun to answer them.
    drafts: HashMap<String, bool>,
}

impl State {
    /// What a call gets instead of asking while other questions are open. Nothing guesses that two questions mean
    /// the same, and no part of a group is dropped in silence.
    fn already_pending(&self, questions: &[Question], append: bool) -> Option<String> {
        let asked = |title: &str| self.pending.iter().any(|r| r.questions.iter().any(|q| q.title == title));
        if self.pending.is_empty() || (append && !questions.iter().any(|q| asked(&q.title))) {
            return None;
        }
        let titles = |r: &Request| r.questions.iter().map(|q| json!(q.title)).collect::<Vec<_>>();
        let pending: Vec<Value> =
            self.pending.iter().map(|r| json!({"request_id": r.id, "questions": titles(r)})).collect();
        let message = "Nothing added. Wait with request_id and wait=true, or use append=true with only new \
                       questions and distinct titles.";
        let result = json!({"status": "already_pending", "pending": pending, "message": message});
        Some(pyjson::to_string(&result, pyjson::UNICODE))
    }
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
        state.drafts.remove(id);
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

    /// Whether the person has begun to answer a request. What they typed stays with the interface.
    pub fn draft(&self, id: &str, active: bool) {
        if let Some(drafted) = self.state.lock().unwrap().drafts.get_mut(id) {
            *drafted = active;
        }
    }

    /// The turn is over. After a reply, the questions it asked without waiting expire, except those the person has
    /// begun to answer: the model went on without them. After a failure all stay open.
    pub fn finish_turn(&self, replied: bool) {
        let mut state = self.state.lock().unwrap();
        let drafts = std::mem::take(&mut state.drafts);
        let before = state.pending.len();
        if replied {
            state.pending.retain(|r| r.wait || drafts.get(&r.id) != Some(&false));
        }
        let expired = state.pending.len() < before;
        drop(state);
        if expired {
            self.notify();
        }
    }

    /// The turn was stopped: its questions are dismissed.
    pub fn clear(&self) {
        let mut state = self.state.lock().unwrap();
        state.pending.clear();
        state.drafts.clear();
        drop(state);
        self.notify();
    }
}

impl UserInput for Questions {
    fn spec(&self) -> Value {
        spec()
    }

    fn call(&self, args: &Value, shared: &Shared) -> Result<String, TurnError> {
        let call = parse(args).map_err(|e| TurnError::Io(format!("ValueError: {e}")))?;
        let mut state = self.state.lock().unwrap();
        if shared.is_cancelled() {
            return Err(TurnError::Cancelled);
        }
        let (id, wait) = match call {
            Call::WaitFor(id) => {
                // An answer given a moment ago is already on its way as a message. It is never given twice.
                let Some(request) = state.pending.iter_mut().find(|r| r.id == id) else {
                    let message = "Check for a reply with this ID. Do not infer an answer.";
                    return Ok(pyjson::dumps(&json!({"status": "not_pending", "request_id": id, "message": message})));
                };
                request.wait = true;
                (id, true)
            }
            Call::Ask { questions, wait, append } => {
                if let Some(existing) = state.already_pending(&questions, append) {
                    return Ok(existing);
                }
                let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
                state.pending.push(Request { id: id.clone(), wait, questions });
                if !wait {
                    state.drafts.insert(id.clone(), false);
                }
                (id, wait)
            }
        };
        if wait {
            state.ready = None;
        }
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
            (json!({"questions": [{"title": "A?"}], "append": 1}), "append must be a boolean"),
            (json!({"request_id": "a1"}), "only request_id and wait=true"),
            (json!({"request_id": "a1", "wait": false}), "only request_id and wait=true"),
            (json!({"request_id": " ", "wait": true}), "only request_id and wait=true"),
            (json!({"request_id": "a\nb", "wait": true}), "only request_id and wait=true"),
            (json!({"request_id": null, "wait": true}), "only request_id and wait=true"),
            (json!({"request_id": "a1", "wait": true, "append": true}), "only request_id and wait=true"),
            (json!({"request_id": "a1", "wait": true, "questions": []}), "only request_id and wait=true"),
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
        let asked = parse(&json!({"questions": [{"title": "Größe 是?", "options": ["é", "✓ 1"]}]})).unwrap();
        let question = Question { title: "Größe 是?".into(), options: vec!["é".into(), "✓ 1".into()] };
        assert_eq!(asked, Call::Ask { questions: vec![question], wait: false, append: false });
        assert_eq!(parse(&json!({"wait": true, "request_id": "a1"})).unwrap(), Call::WaitFor("a1".into()));
    }

    #[test]
    fn receipts() {
        assert_eq!(receipt(r#"{"status": "pending", "request_id": "x"}"#).0, "Asked");
        assert_eq!(receipt(r#"{"status": "skipped", "request_id": "x"}"#).0, "Skipped");
        assert_eq!(receipt(r#"{"status": "already_pending", "pending": []}"#).0, "Pending");
        assert_eq!(receipt(r#"{"status": "not_pending", "request_id": "x"}"#).0, "Not pending");
        assert_eq!(pending_id(r#"{"status": "pending", "request_id": "x"}"#).as_deref(), Some("x"));
        assert_eq!(pending_id(r#"{"status": "skipped", "request_id": "x"}"#), None);
        assert_eq!(pending_id("it failed"), None);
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

    fn ask(titles: &[&str], more: Value) -> Value {
        let questions: Vec<Value> = titles.iter().map(|t| json!({"title": t})).collect();
        let mut args = json!({"questions": questions});
        args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        args
    }

    fn id_of(result: &str) -> String {
        pending_id(result).unwrap_or_else(|| panic!("{result}"))
    }

    #[test]
    fn open_questions_are_not_asked_again_and_new_ones_are_added_only_on_purpose() {
        // Upstream #1156: a model that asked again left the person with two cards for one decision.
        let (q, shared) = (Questions::default(), Shared::default());
        let id = id_of(&q.call(&ask(&["Größe?"], json!({})), &shared).unwrap());
        let refused = format!(
            "{{\"status\": \"already_pending\", \"pending\": [{{\"request_id\": \"{id}\", \"questions\": \
             [\"Größe?\"]}}], \"message\": \"Nothing added. Wait with request_id and wait=true, or use append=true \
             with only new questions and distinct titles.\"}}"
        );
        for again in [
            ask(&["Other?"], json!({})),
            ask(&["Other?"], json!({"wait": true})),
            ask(&["Other?", "Größe?"], json!({"append": true})),
        ] {
            assert_eq!(q.call(&again, &shared).unwrap(), refused, "{again}");
        }
        assert_eq!(q.pending().len(), 1);
        id_of(&q.call(&ask(&["Other?"], json!({"append": true})), &shared).unwrap());
        assert_eq!(q.pending().len(), 2);
    }

    #[test]
    fn a_request_can_be_waited_for_later() {
        let (q, shared) = (Questions::default(), Shared::default());
        let id = id_of(&q.call(&ask(&["A?"], json!({})), &shared).unwrap());
        let wait = json!({"request_id": id, "wait": true});
        std::thread::scope(|s| {
            let result = s.spawn(|| q.call(&wait, &shared).unwrap());
            while !q.pending()[0].wait {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(q.answer(&id, Some(&["1".into()])).unwrap(), None, "the tool returns it, not a message");
            let expected = format!(
                "{{\"status\": \"answered\", \"request_id\": \"{id}\", \"answers\": [{{\"question\": \"A?\", \
                 \"answer\": \"1\"}}]}}"
            );
            assert_eq!(result.join().unwrap(), expected);
        });
        let gone = format!(
            "{{\"status\": \"not_pending\", \"request_id\": \"{id}\", \"message\": \"Check for a reply with this \
             ID. Do not infer an answer.\"}}"
        );
        assert_eq!(q.call(&wait, &shared).unwrap(), gone);
    }

    #[test]
    fn questions_expire_with_the_reply_unless_the_person_has_begun_to_answer() {
        let (q, shared) = (Questions::default(), Shared::default());
        let new = |title: &str| id_of(&q.call(&ask(&[title], json!({"append": true})), &shared).unwrap());
        let open = || q.pending().into_iter().map(|r| r.id).collect::<Vec<_>>();
        let (kept, erased, left) = (new("A?"), new("B?"), new("C?"));
        q.draft(&kept, true);
        q.draft(&erased, true);
        q.draft(&erased, false);
        q.finish_turn(true);
        assert_eq!(open(), std::slice::from_ref(&kept), "{erased} and {left} have no draft");
        q.draft(&kept, false);
        q.finish_turn(true);
        assert_eq!(open(), std::slice::from_ref(&kept), "it is of an earlier turn");
        let failed = new("D?");
        q.finish_turn(false);
        q.finish_turn(true);
        assert_eq!(open(), [kept, failed], "the turn failed: its questions stay for Try again");
    }

    #[test]
    fn a_late_answer_is_read_as_questions_and_answers() {
        let pairs = late_answers("Reply to 0123456789ab:\nA?\n1\nB?\n2").unwrap();
        assert_eq!(pairs, [("A?", "1"), ("B?", "2")]);
        assert_eq!(late_answers("Reply to 0123456789ab:\nSkipped."), Some(vec![("", "Skipped")]));
        for other in ["Reply to 0123456789ab:\nA?\n1\n2", "Reply to Anna:\nA?\n1", "Reply to 0123456789ab:", "Hello"] {
            assert_eq!(late_answers(other), None, "{other}");
        }
    }
}
