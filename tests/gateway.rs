//! A gateway of the settings and the conversations started with it. A binary of its own: the settings are shared by
//! all tests of one.

mod common;

use common::*;
use freehand::chat::Chat;
use freehand::session;
use serde_json::{json, Map, Value};

#[test]
fn a_session_changes_models_with_the_gateway_it_was_started_with() {
    // Upstream 2ad3d37: "Existing sessions keep their saved gateway settings."
    setup();
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().canonicalize().unwrap();
    let gateway =
        |rules: Value| json!({"api_base": "http://127.0.0.1:9/v1", "api_key_env": KEY_ENV, "model_providers": rules});
    let open = || {
        let chosen = json!({"model": "team-a"});
        let d = session::create(Some(&cwd), true, chosen.as_object().unwrap(), true).unwrap();
        Chat::open(&d).unwrap()
    };
    let mut plain = open();
    session::save_setting("gateway", gateway(json!({"team-writer": "anthropic"}))).unwrap();
    let mut chat = open();
    session::save_setting("gateway", gateway(json!({"team-writer": "copilot"}))).unwrap();

    chat.set_model("team-writer").unwrap();
    assert_eq!((chat.provider().as_str(), &chat.cfg["api_base"]), ("anthropic", &json!("http://127.0.0.1:9")));
    chat.set_model("gw-kimi-k3").unwrap();
    assert_eq!((chat.provider().as_str(), &chat.cfg["api_base"]), ("openai-chat", &json!("http://127.0.0.1:9/v1")));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(chat.dir.as_ref().unwrap().join("config.json")).unwrap())
            .unwrap();
    assert_eq!((&saved["provider"], &saved["model"]), (&json!("openai-chat"), &json!("gw-kimi-k3")));
    plain.set_model("team-writer").unwrap();
    assert_eq!(plain.provider(), "openai-responses", "it was started without a gateway");

    // a new conversation says what is wrong, and starts once the file is mended
    let mut new = Chat::new_with(&cwd, true, Map::new());
    assert!(new.settings_problem().unwrap().contains("model_providers"));
    assert!(new.send("hi", std::sync::Arc::new(|| {})).unwrap_err().contains("model_providers"));
    assert!(new.set_model("team-b").is_err() && new.dir.is_none());
    session::save_setting("gateway", gateway(json!({}))).unwrap();
    new.set_model("team-b").unwrap();
    assert_eq!((new.settings_problem(), new.model().as_str()), (None, "team-b"));
    session::save_setting("gateway", Value::Null).unwrap();
}
