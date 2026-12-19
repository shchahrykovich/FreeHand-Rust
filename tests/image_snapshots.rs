//! An explicit local image is a snapshot of what was seen, not a live link to a changing file (upstream #678).

mod common;

use base64::Engine;
use common::*;
use serde_json::{json, Value};
use std::path::Path;

fn png() -> Vec<u8> {
    unb64(PNG_B64)
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn picture(url: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": url, "detail": "low"}})
}

/// Append a message to transcript.json, as the model does through bash to view images.
fn add(root: &Path, parts: &[Value]) {
    let mut items = if root.join("transcript.json").exists() { transcript(root) } else { vec![] };
    let mut content = vec![json!({"type": "text", "text": "inspect"})];
    content.extend(parts.iter().cloned());
    items.push(json!({"role": "user", "content": content}));
    std::fs::write(root.join("transcript.json"), json!({"items": items}).to_string()).unwrap();
}

fn sent_images(body: &Value) -> Vec<Value> {
    let messages = body["messages"].as_array().unwrap();
    let parts = messages.iter().filter_map(|m| m["content"].as_array()).flatten();
    parts.filter(|p| p["type"] == "image_url").map(|p| p["image_url"].clone()).collect()
}

fn blobs(root: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root.join("image-blobs")).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default()
}

fn raw_transcript(root: &Path) -> String {
    std::fs::read_to_string(root.join("transcript.json")).unwrap()
}

fn chat_config() -> Value {
    json!({"model": "some-model", "provider": "openai-chat"})
}

#[test]
fn a_snapshot_is_stable_across_edits_restarts_and_same_name_reuse() {
    let fake = serve(vec![chat_text("ok"), chat_text("ok"), chat_text("ok")]);
    let (tmp, root) = session(&fake, chat_config(), "unused");
    let path = tmp.path().join("work/screen shot.png");
    std::fs::write(&path, png()).unwrap();
    let uri = url::Url::from_file_path(&path).unwrap().to_string();
    let mut a = agent(&root);
    a.start().unwrap();
    add(&root, &[picture(&uri), picture("screen shot.png")]);
    assert_eq!(a.submit("inspect", vec![], true).unwrap().0, "replied");
    let first = sent_images(&fake.requests.lock().unwrap()[0].body);
    let expected = json!({"url": format!("data:image/png;base64,{}", b64(&png())), "detail": "low"});
    assert_eq!(first, [expected.clone(), expected]);
    assert_eq!(blobs(&root).len(), 1);
    assert!(!raw_transcript(&root).contains("base64"));

    let mut second = png();
    second.extend(b"second");
    std::fs::write(&path, &second).unwrap();
    add(&root, &[picture(&path.to_string_lossy())]);
    assert_eq!(a.submit("compare", vec![], true).unwrap().0, "replied");
    let both = sent_images(&fake.requests.lock().unwrap()[1].body);
    assert_eq!(both[..2], first);
    assert_eq!(both[2]["url"], format!("data:image/png;base64,{}", b64(&second)));

    std::fs::remove_file(&path).unwrap();
    assert_eq!(agent(&root).run().unwrap(), 0);
    assert_eq!(sent_images(&fake.requests.lock().unwrap()[2].body), both);
}

#[test]
fn a_missing_or_invalid_image_does_not_remove_its_valid_neighbours() {
    let fake = serve(vec![responses_text("ok")]);
    let (tmp, root) = session(&fake, json!({"model": "gpt-6.1-sol"}), "unused");
    std::fs::write(tmp.path().join("work/a.png"), png()).unwrap();
    std::fs::write(tmp.path().join("work/b.png"), "not an image").unwrap();
    let mut a = agent(&root);
    a.start().unwrap();
    let urls = ["a.png", "./b.png", "file:///nonexistent/image.png", "https://example.test/ok.png"];
    let parts: Vec<Value> = urls.iter().map(|u| json!({"type": "input_image", "image_url": u})).collect();
    a.items = vec![json!({"type": "message", "role": "user", "content": parts})];
    a.save_transcript(true).unwrap();
    a.save_meta();
    assert_eq!(agent(&root).run().unwrap(), 0);
    let sent = fake.requests.lock().unwrap()[0].body["input"][0]["content"].clone();
    let kinds: Vec<&str> = sent.as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["input_image", "input_text", "input_text", "input_image"]);
    assert!(sent[0]["image_url"].as_str().unwrap().starts_with("data:image/png;base64,"));
    assert_eq!(sent[1]["text"], "[harness] image not sent: not a supported PNG, JPEG, GIF or WEBP image.");
    assert_eq!(
        sent[2]["text"],
        "[harness] image not sent: image is outside the working, attachment and temporary directories."
    );
    assert_eq!(sent[3]["image_url"], "https://example.test/ok.png");
}

#[test]
fn a_fork_and_a_provider_switch_replay_the_same_snapshot() {
    setup();
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("plot.png");
    std::fs::write(&path, png()).unwrap();
    let fake = serve(vec![]);
    let config = json!({"provider": "openai-chat", "api_base": fake.base, "model": "demo"});
    let d = freehand::session::create(Some(work.path()), true, config.as_object().unwrap(), true).unwrap();
    let mut a = agent(&d);
    a.start().unwrap();
    a.items = vec![json!({"role": "user", "content": [picture(&path.to_string_lossy())]})];
    a.save_transcript(true).unwrap();
    a.save_meta();
    std::fs::remove_file(&path).unwrap();
    let branch = freehand::session::fork(&d).unwrap();
    std::fs::remove_dir_all(&d).unwrap(); // the branch must not need the session it came from
    let mut other = agent(&branch);
    other.start().unwrap();
    for target in ["openai-responses", "anthropic", "openai-chat"] {
        other.switch_api("demo", target, serde_json::Map::new()).unwrap();
        let wire = freehand::runtime::imagefiles::outgoing(&other.items, target, &branch);
        assert!(json!(wire).to_string().contains(&b64(&png())), "{target}: {wire:?}");
        assert!(!raw_transcript(&branch).contains("base64"), "{target}");
        assert!(raw_transcript(&branch).contains("freehand-image:"), "{target}");
    }
}

#[test]
fn only_explicit_local_attachments_of_the_person_are_read() {
    for bad in ["file://other-host/shot.png", "file:///etc/shot.png", "freehand-image:invalid"] {
        let fake = serve(vec![chat_text("ok")]);
        let (_tmp, root) = session(&fake, chat_config(), "unused");
        add(&root, &[picture(bad), json!({"type": "text", "text": "file:///tmp/text.png"})]);
        let mut a = agent(&root);
        a.start().unwrap();
        a.save_meta();
        assert_eq!(a.run().unwrap(), 0);
        let sent = fake.requests.lock().unwrap()[0].body["messages"][1]["content"].clone();
        assert_eq!(sent[1]["type"], "text", "{bad}");
        assert!(sent[1]["text"].as_str().unwrap().contains("image not sent"), "{bad}");
        assert_eq!(sent[2]["text"], "file:///tmp/text.png");
        assert!(!root.join("image-blobs").exists());
    }
}

#[test]
fn oversize_and_damaged_snapshots_are_not_sent() {
    let fake = serve(vec![chat_text("ok"), chat_text("ok")]);
    let mut config = chat_config();
    config["image_max_bytes"] = json!(png().len());
    let (tmp, root) = session(&fake, config, "unused");
    let mut large = png();
    large.extend(b"oversize");
    std::fs::write(tmp.path().join("work/small.png"), png()).unwrap();
    std::fs::write(tmp.path().join("work/large.png"), &large).unwrap();
    let mut a = agent(&root);
    a.start().unwrap();
    add(&root, &[picture("small.png"), picture("large.png")]);
    assert_eq!(a.submit("inspect", vec![], true).unwrap().0, "replied");
    assert_eq!(sent_images(&fake.requests.lock().unwrap()[0].body).len(), 1);
    std::fs::write(&blobs(&root)[0], &large).unwrap();
    assert_eq!(a.submit("next", vec![], true).unwrap().0, "replied");
    let reqs = fake.requests.lock().unwrap().clone();
    assert!(sent_images(&reqs[1].body).is_empty());
    assert!(reqs[1].body.to_string().contains("[harness] image not sent: image snapshot has changed."));
}

#[test]
fn an_older_history_is_resolved_before_its_first_request() {
    let fake = serve(vec![chat_text("ok")]);
    let (tmp, root) = session(&fake, chat_config(), "unused");
    let path = tmp.path().join("work/plot #1.png");
    std::fs::write(&path, png()).unwrap();
    let uri = url::Url::from_file_path(&path).unwrap().to_string().replace("file:///", "FILE://localhost/");
    add(&root, &[picture(&uri)]);
    agent(&root).save_meta();
    assert_eq!(agent(&root).run().unwrap(), 0);
    let sent = sent_images(&fake.requests.lock().unwrap()[0].body);
    assert!(sent[0]["url"].as_str().unwrap().ends_with(&b64(&png())));
    assert!(raw_transcript(&root).contains("freehand-image:"));
}

#[test]
fn an_image_block_with_a_path_goes_to_claude_as_its_snapshot() {
    // in a message and inside a tool result
    for nested in [false, true] {
        for readable in [false, true] {
            let fake = serve(vec![anthropic_reply(&[json!({"type": "text", "text": "seen"})], "end_turn")]);
            let config = json!({"model": "claude-opus-5-5", "provider": "anthropic", "api_base": fake.base});
            let (tmp, root) = session(&fake, config, "unused");
            let path = tmp.path().join("work/image.png");
            if readable {
                std::fs::write(&path, png()).unwrap();
            }
            let image = json!({"type": "image", "path": path, "cache_control": {"type": "ephemeral"}});
            let mut items = vec![json!({"role": "user", "content": [{"type": "text", "text": "look"}]})];
            if nested {
                items.push(json!({"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "bash",
                    "input": {}}]}));
                items.push(json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1",
                    "content": [image]}]}));
            } else {
                items.push(json!({"role": "user", "content": [image]}));
            }
            std::fs::write(root.join("transcript.json"), json!({"items": items}).to_string()).unwrap();
            agent(&root).save_meta();
            assert_eq!(agent(&root).run().unwrap(), 0);
            let block = |items: &[Value]| {
                let content = &items.iter().filter(|m| m["role"] == "user").nth(1).unwrap()["content"][0];
                if nested { &content["content"][0] } else { content }.clone()
            };
            let body = fake.requests.lock().unwrap()[0].body.clone();
            let (sent, kept) = (block(body["messages"].as_array().unwrap()), block(&transcript(&root)));
            assert_eq!(sent["cache_control"], json!({"type": "ephemeral"}));
            if readable {
                assert_eq!(sent["source"], json!({"type": "base64", "media_type": "image/png", "data": b64(&png())}));
                let digest = kept["source"]["url"].as_str().unwrap().strip_prefix("freehand-image:").unwrap();
                assert_eq!(std::fs::read(root.join("image-blobs").join(digest)).unwrap(), png());
            } else {
                let text = "[harness] image not sent: image does not exist or is not a regular file.";
                assert_eq!((&sent["text"], &kept["text"]), (&json!(text), &json!(text)));
            }
        }
    }
}

/// Each picture format as a download or a screenshot leaves it when it is cut short, and a PNG with a wrong checksum.
fn damaged_images() -> Vec<(&'static str, Vec<u8>)> {
    let cut = |data: &str, n: usize| {
        let mut data = unb64(data);
        data.truncate(data.len() - n);
        data
    };
    let mut crc = png();
    let at = crc.len() - 13;
    crc[at] ^= 1;
    vec![
        ("header", png()[..8].to_vec()),
        ("png", cut(PNG_B64, 1)),
        ("png-crc", crc),
        ("jpeg", cut(JPEG_B64, 2)),
        ("gif", cut(GIF_B64, 1)),
        ("webp", cut(WEBP_B64, 1)),
    ]
}

#[test]
fn a_damaged_image_is_neither_kept_nor_sent_beside_a_whole_one() {
    // Upstream #793: an image still being written was frozen, and the service refused every later request.
    for (name, damaged) in damaged_images() {
        let fake = serve(vec![chat_text("ok"), chat_text("ok")]);
        let (tmp, root) = session(&fake, chat_config(), "unused");
        std::fs::write(tmp.path().join("work/good.png"), png()).unwrap();
        std::fs::write(tmp.path().join("work/partial"), &damaged).unwrap();
        let mut a = agent(&root);
        a.start().unwrap();
        add(&root, &[picture("partial"), picture("good.png")]);
        assert_eq!(a.submit("inspect", vec![], true).unwrap().0, "replied");
        assert_eq!(agent(&root).run().unwrap(), 0);
        let reqs = fake.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2, "{name}");
        for r in &reqs {
            let whole = json!({"url": format!("data:image/png;base64,{PNG_B64}"), "detail": "low"});
            assert_eq!(sent_images(&r.body), [whole], "{name}");
            assert!(r.body["messages"].to_string().contains("image not sent"), "{name}");
        }
        let kept: Vec<Vec<u8>> = blobs(&root).iter().map(|p| std::fs::read(p).unwrap()).collect();
        assert_eq!(kept, [png()], "{name}");
    }
}

#[test]
fn whole_images_of_every_format_are_sent() {
    let gif89 = [b"GIF89a", &unb64(GIF_B64)[6..]].concat();
    for (mime, data) in [
        ("image/png", png()),
        ("image/jpeg", unb64(JPEG_B64)),
        ("image/gif", unb64(GIF_B64)),
        ("image/gif", gif89),
        ("image/webp", unb64(WEBP_B64)),
    ] {
        let fake = serve(vec![chat_text("ok")]);
        let (tmp, root) = session(&fake, chat_config(), "unused");
        std::fs::write(tmp.path().join("work/picture"), &data).unwrap();
        let mut a = agent(&root);
        a.start().unwrap();
        add(&root, &[picture("picture")]);
        assert_eq!(a.submit("inspect", vec![], true).unwrap().0, "replied");
        let sent = sent_images(&fake.requests.lock().unwrap()[0].body);
        assert_eq!(sent, [json!({"url": format!("data:{mime};base64,{}", b64(&data)), "detail": "low"})]);
    }
}

#[test]
fn an_old_snapshot_of_an_incomplete_png_is_skipped_on_resume() {
    let fake = serve(vec![chat_text("ok"), chat_text("ok")]);
    let (_tmp, root) = session(&fake, chat_config(), "unused");
    // An earlier version froze the incomplete image, so its digest still matches the file.
    let damaged = &png()[..8];
    let digest = freehand::util::sha_hex(damaged);
    std::fs::create_dir(root.join("image-blobs")).unwrap();
    std::fs::write(root.join("image-blobs").join(&digest), damaged).unwrap();
    add(&root, &[picture(&format!("freehand-image:{digest}"))]);
    agent(&root).save_meta();
    assert_eq!(agent(&root).run().unwrap(), 0);
    let mut a = agent(&root);
    a.start().unwrap();
    assert_eq!(a.submit("continue", vec![], true).unwrap().0, "replied");
    let reqs = fake.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    for r in &reqs {
        assert!(sent_images(&r.body).is_empty());
        assert!(r.body["messages"].to_string().contains("image not sent"));
    }
}
