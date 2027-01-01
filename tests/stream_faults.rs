//! Replies that fail, end early or have another shape than their protocol gives them, after the HTTP 200: what is
//! asked again, what ends the turn, and what the person is told.

mod common;

use common::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// One message to a Claude service that gives `replies` in turn; the outcome and the number of requests.
fn ask_claude(replies: Vec<Reply>, config: Value) -> ((String, String), usize, String) {
    let fake = serve(replies);
    let mut cfg = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base});
    cfg.as_object_mut().unwrap().extend(config.as_object().unwrap().clone());
    let (_tmp, root) = session(&fake, cfg, "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    let outcome = a.submit("hello", vec![], true).unwrap();
    let requests = fake.requests.lock().unwrap().clone();
    assert!(requests.iter().all(|r| r.body == requests[0].body), "the same request goes out again");
    (outcome, requests.len(), json!(transcript(&root)).to_string())
}

/// What the retries after `fault` give as their reason.
fn retry_details(fault: Reply) -> Vec<String> {
    let fake = serve(vec![fault, done()]);
    let cfg = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base});
    let (_tmp, root) = session(&fake, cfg, "t");
    let mut a = agent(&root);
    let details = Arc::new(Mutex::new(vec![]));
    let seen = details.clone();
    a.observer = Some(Box::new(move |kind, data| {
        if kind == "retry" {
            seen.lock().unwrap().push(data["detail"].as_str().unwrap().to_string());
        }
    }));
    assert_eq!(a.run().unwrap(), 0);
    let details = details.lock().unwrap().clone();
    details
}

fn done() -> Reply {
    anthropic_reply(&[json!({"type": "text", "text": "done"})], "end_turn")
}

/// A Messages stream that fails with `event` in the middle of its text.
fn fails_with(event: &str) -> Reply {
    let head = [
        json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "m",
            "content": [], "usage": {"input_tokens": 1, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "half a reply"}}),
    ];
    Reply::Sse(format!("{}event: error\ndata: {event}\n\n", sse(&head)))
}

fn error_event(error: Value) -> Reply {
    fails_with(&json!({"type": "error", "error": error}).to_string())
}

fn replied(text: &str) -> (String, String) {
    ("replied".into(), text.into())
}

#[test]
fn an_error_inside_a_claude_stream_is_retried() {
    // Upstream #549
    let errors = [
        json!({"type": "overloaded_error", "message": "Fake failure."}),
        json!({"type": "api_error", "message": "Fake failure."}),
        json!({"type": "rate_limit_error", "message": "Fake failure."}),
        json!({"type": "internal_server_error", "message": "Fake failure."}), // a gateway's own name for it
        json!({"type": null, "code": "500", "message": "Fake failure."}),
        json!("Fake failure."),
    ];
    let running = errors.map(|error| {
        std::thread::spawn(move || {
            let (outcome, requests, kept) = ask_claude(vec![error_event(error.clone()), done()], json!({}));
            assert_eq!((outcome, requests), (replied("done"), 2), "{error}");
            assert!(!kept.contains("half a reply") && !kept.contains("Fake failure"), "{kept}");
        })
    });
    for case in running {
        case.join().unwrap();
    }
}

#[test]
fn a_plain_text_error_inside_a_claude_stream_is_retried_and_said() {
    let (outcome, requests, _) = ask_claude(vec![fails_with("upstream died"), done()], json!({}));
    assert_eq!((outcome, requests), (replied("done"), 2));
    let ((status, summary), requests, _) =
        ask_claude(vec![fails_with("upstream died")], json!({"stream_max_retries": 0}));
    assert_eq!((&*status, requests), ("error", 1));
    assert!(summary.contains("upstream died"), "{summary}");
}

#[test]
fn a_permanent_error_inside_a_claude_stream_is_not_retried() {
    for error in [
        json!({"type": "invalid_request_error", "message": "Bad param."}),
        json!({"type": "authentication_error", "message": "Bad param."}),
        json!({"type": "permission_error", "message": "Bad param."}),
        json!({"type": "gateway_error", "code": "insufficient_quota", "message": "Bad param."}),
    ] {
        let ((status, _), requests, _) = ask_claude(vec![error_event(error.clone()), done()], json!({}));
        assert_eq!((&*status, requests), ("error", 1), "{error}");
    }
}

#[test]
fn errors_inside_a_claude_stream_stop_at_the_stream_retry_limit() {
    let fault = || error_event(json!({"type": "api_error", "message": "Fake failure."}));
    let ((status, summary), requests, _) =
        ask_claude(vec![fault(), fault(), fault(), done()], json!({"stream_max_retries": 2}));
    assert_eq!((&*status, requests), ("error", 3));
    assert!(summary.contains("Fake failure."), "{summary}");
}

#[test]
fn a_claude_stream_without_any_event_is_retried() {
    // Upstream #542
    let (outcome, requests, _) = ask_claude(vec![Reply::Sse(String::new()), done()], json!({}));
    assert_eq!((outcome, requests), (replied("done"), 2));
    assert_eq!(retry_details(Reply::Sse(String::new())), ["the stream ended before message_stop (no message)"]);
}

// ---- replies whose JSON has another shape than the protocol gives it (upstream #1488) ----

fn hi() -> Value {
    json!({"model": "m", "choices": [{"index": 0, "delta": {"content": "hi"}}]})
}

fn stop(usage: Value) -> Value {
    let mut chunk = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    if !usage.is_null() {
        chunk["usage"] = usage;
    }
    chunk
}

fn chat(chunks: &[Value]) -> String {
    sse(chunks) + "data: [DONE]\n\n"
}

/// A Messages stream with `start` and `delta` as its token usage (null: none), and `message` laid over its message.
fn claude(start: Value, delta: Value, message: Value) -> String {
    let mut first = json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [],
        "stop_reason": null, "stop_sequence": null});
    if !start.is_null() {
        first["usage"] = start;
    }
    first.as_object_mut().unwrap().extend(message.as_object().unwrap().clone());
    let mut last = json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}});
    if !delta.is_null() {
        last["usage"] = delta;
    }
    sse(&[
        json!({"type": "message_start", "message": first}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hi"}}),
        json!({"type": "content_block_stop", "index": 0}),
        last,
        json!({"type": "message_stop"}),
    ])
}

fn responses(usage: Value, content: Value) -> String {
    sse(&[
        json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "message", "role": "assistant", "content": content}}),
        json!({"type": "response.completed", "response": {"id": "r", "status": "completed", "usage": usage}}),
    ])
}

fn hi_parts() -> Value {
    json!([{"type": "output_text", "text": "hi"}])
}

/// One message to a service that gives `reply` every time: the outcome, the tokens counted in and out, the number of
/// requests, and whether the transcript has an answer.
fn ask(provider: &str, reply: impl Fn() -> Reply) -> ((String, String), (i64, i64), usize, bool) {
    let fake = serve((0..8).map(|_| reply()).collect());
    let mut cfg = json!({"model": "some-model", "provider": provider});
    if provider == "anthropic" {
        cfg["api_base"] = json!(fake.base);
    }
    let (_tmp, root) = session(&fake, cfg, "unused");
    let mut a = agent(&root);
    a.start().unwrap();
    let outcome = a.submit("hello", vec![], true).unwrap();
    let tokens = |k: &str| a.meta[k].as_i64().unwrap();
    let requests = fake.requests.lock().unwrap().len();
    let answered = transcript(&root).iter().any(|i| i["role"] == "assistant");
    (outcome, (tokens("input_tokens"), tokens("output_tokens")), requests, answered)
}

/// A reply as SSE events, or as one JSON body.
#[derive(Debug)]
enum Sent {
    Events(String),
    Body(Value),
}
use Sent::{Body, Events};

impl Sent {
    fn reply(&self) -> Reply {
        match self {
            Events(text) => Reply::Sse(text.clone()),
            Body(v) => Reply::Status(200, v.to_string()),
        }
    }
}

/// Check the cases at the same time: a retry waits.
fn at_once<T: Sync>(cases: &[T], check: impl Fn(&T) + Sync) {
    let check = &check;
    std::thread::scope(|s| {
        for case in cases {
            s.spawn(move || check(case));
        }
    });
}

#[test]
fn an_answer_with_empty_events_or_odd_usage_is_kept() {
    let usage = || json!({"prompt_tokens": 7, "completion_tokens": 2});
    let with = |k: &str, v: Value| {
        let mut u = usage();
        u[k] = v;
        u
    };
    let mut cases = vec![];
    for odd in [
        json!(null),
        json!([]),
        json!("ping"),
        json!(1),
        json!({"choices": [null]}),
        json!({"choices": null}),
        json!({"choices": [{"delta": null}]}),
    ] {
        cases.push(("openai-chat", Events(chat(&[odd, hi(), stop(usage())])), (7, 2)));
    }
    for odd in [json!("none"), json!([1]), json!(5)] {
        cases.push(("openai-chat", Events(chat(&[hi(), stop(odd)])), (0, 0)));
    }
    let mut odd_details = with("prompt_tokens_details", json!(5));
    odd_details["completion_tokens_details"] = json!("x");
    let message = json!({"message": {"content": "hi"}, "finish_reason": "stop"});
    cases.extend([
        ("openai-chat", Events(chat(&[hi(), stop(odd_details)])), (7, 2)),
        ("openai-chat", Events(chat(&[hi(), stop(with("prompt_tokens", json!("n/a")))])), (0, 2)),
        ("openai-chat", Events(chat(&[hi(), stop(with("prompt_tokens", json!("7")))])), (7, 2)),
        ("openai-chat", Events(chat(&[hi(), stop(usage()), json!({"choices": [], "usage": "none"})])), (7, 2)),
        ("openai-chat", Body(json!({"choices": [message], "usage": "none"})), (0, 0)),
        ("anthropic", Events(claude(json!(null), json!({"output_tokens": 2}), json!({}))), (0, 2)),
        ("anthropic", Events(claude(json!({"input_tokens": 7, "output_tokens": 1}), json!(null), json!({}))), (7, 1)),
        ("anthropic", Events(claude(json!(null), json!(null), json!({}))), (0, 0)),
        ("anthropic", Events(claude(json!("none"), json!("none"), json!({}))), (0, 0)),
        ("anthropic", Events(claude(json!("none"), json!({"output_tokens": 2}), json!({}))), (0, 2)),
        (
            "openai-responses",
            Events(format!("data: null\n\ndata: []\n\n{}", responses(json!(null), hi_parts()))),
            (0, 0),
        ),
        // an empty event under the name of the last one
        (
            "openai-responses",
            Events(format!(
                "event: response.completed\ndata: null\n\n{}",
                responses(json!({"input_tokens": 7, "output_tokens": 2}), hi_parts())
            )),
            (7, 2),
        ),
        ("openai-responses", Events(responses(json!("none"), hi_parts())), (0, 0)),
        (
            "openai-responses",
            Events(responses(json!({"input_tokens": 7, "output_tokens": 2, "input_tokens_details": 3}), hi_parts())),
            (7, 2),
        ),
    ]);
    at_once(&cases, |(provider, sent, tokens)| {
        let (outcome, counted, requests, _) = ask(provider, || sent.reply());
        assert_eq!((outcome, counted, requests), (replied("hi"), *tokens, 1), "{provider}: {sent:?}");
    });
}

#[test]
fn a_reply_in_another_format_says_so_after_one_retry() {
    let one = |choice: Value| Events(chat(&[json!({"choices": [choice]}), stop(json!(null))]));
    let call = |function: Value| one(json!({"delta": {"tool_calls": [{"index": 0, "id": "c", "function": function}]}}));
    let whole = |message: Value| Body(json!({"choices": [{"message": message, "finish_reason": "stop"}]}));
    let block = |event: Value| {
        let start = json!({"type": "message_start", "message": {"role": "assistant", "content": []}});
        Events(sse(&[start, event]))
    };
    let cases = [
        ("openai-chat", Events(chat(&[json!({"choices": {"delta": {"content": "hi"}}}), stop(json!(null))]))),
        ("openai-chat", one(json!("hi"))),
        ("openai-chat", one(json!({"delta": "hi"}))),
        ("openai-chat", one(json!({"delta": {"content": [{"type": "text", "text": "hi"}]}}))),
        // never a command run without the arguments the model gave
        ("openai-chat", call(json!({"name": "bash", "arguments": {"command": "true"}}))),
        ("openai-chat", Body(json!({"choices": ["hi"]}))),
        ("openai-chat", Body(json!({"choices": {"message": "hi"}}))),
        ("openai-chat", whole(json!({"content": "hi", "tool_calls": ["hi"]}))),
        ("anthropic", Events(sse(&[json!({"type": "message_start"})]))),
        (
            "anthropic",
            Events(claude(json!({"input_tokens": 1}), json!({"output_tokens": 1}), json!({"content": null}))),
        ),
        (
            "anthropic",
            Events(format!("event: message\ndata: {}\n\nevent: message\ndata: {}\n\n", hi(), stop(json!(null)))),
        ),
        ("anthropic", block(json!({"type": "content_block_start", "index": 0, "content_block": "hi"}))),
        ("anthropic", block(json!({"type": "content_block_start", "index": 5, "content_block": {}}))),
        (
            "anthropic",
            block(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hi"}})),
        ),
        ("anthropic", block(json!({"type": "message_delta", "delta": "hi"}))),
        ("anthropic", Body(json!({"stop_reason": "end_turn", "content": "hi"}))),
        ("openai-responses", Events(responses(json!(null), json!("hi")))),
        ("openai-responses", Events(responses(json!(null), json!(["hi"])))),
        ("openai-responses", Events(sse(&[json!({"type": "response.completed", "response": "hi"})]))),
        ("openai-responses", Body(json!({"status": "completed", "output": ["hi"]}))),
    ];
    at_once(&cases, |(provider, sent)| {
        let ((status, summary), _, requests, answered) = ask(provider, || sent.reply());
        assert_eq!((&*status, requests), ("error", 2), "{provider}: {sent:?}: {summary}");
        let said = format!("127.0.0.1 sent a reply that could not be read: it is not in the {provider} format (");
        assert!(summary.starts_with(&said), "{sent:?}: {summary}");
        assert!(!answered, "{sent:?}");
    });
}

#[test]
fn usage_in_the_wrong_place_of_a_claude_stream_is_no_crash() {
    let text = claude(json!({"input_tokens": 7}), json!({"output_tokens": 2}), json!({}))
        .replace("\"stop_reason\":\"end_turn\"", "\"stop_reason\":\"end_turn\",\"usage\":\"none\"");
    let (outcome, tokens, requests, _) = ask("anthropic", || Reply::Sse(text.clone()));
    assert_eq!((outcome, tokens, requests), (replied("hi"), (0, 2), 1));
}

#[test]
fn a_chat_error_without_a_code_is_known_by_its_type() {
    let error = json!({"error": {"code": null, "type": "invalid_request_error", "message": "Bad param."}});
    for sent in [Events(sse(std::slice::from_ref(&error))), Body(error.clone())] {
        let ((status, _), _, requests, _) = ask("openai-chat", || sent.reply());
        assert_eq!((&*status, requests), ("error", 1), "{sent:?}");
    }
}

#[test]
fn a_failure_given_as_text_reaches_the_person() {
    let text = "model is overloaded";
    for (provider, event) in [
        ("openai-responses", json!({"type": "error", "error": text})),
        ("openai-responses", json!({"type": "response.failed", "response": {"error": text}})),
        ("openai-chat", json!({"error": text})),
    ] {
        let fake = serve(vec![Reply::Sse(sse(&[event]))]);
        let (_tmp, root) = session(&fake, json!({"model": "m", "provider": provider, "stream_max_retries": 0}), "t");
        let mut a = agent(&root);
        assert_eq!(a.run().unwrap(), 1);
        let summary = a.meta["finish_summary"].as_str().unwrap();
        assert!(summary.ends_with(": model is overloaded."), "{summary}");
    }
}
