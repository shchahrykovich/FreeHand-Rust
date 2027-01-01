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
