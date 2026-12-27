//! Freeze local transcript images once and expand their session-relative references only for requests.

use super::images::image_mime;
use super::providers::{ANTHROPIC, RESPONSES};
use crate::util;
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

pub const PREFIX: &str = "freehand-image:";
pub const DIRECTORY: &str = "image-blobs";
pub const MAX_BYTES: u64 = 20_000_000;

/// Why an image could not be used, in the words the model sees.
type Reason = String;

/// The operating system's own words, without Rust's " (os error 2)".
fn os_reason(e: io::Error) -> Reason {
    let text = e.to_string();
    match (e.raw_os_error(), text.rfind(" (os error ")) {
        (Some(_), Some(at)) => text[..at].to_string(),
        _ => "could not read image".into(),
    }
}

fn find(data: &[u8], what: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?.windows(what.len()).position(|w| w == what).map(|at| from + at)
}

/// Chunk boundaries and checksums, without decompressing untrusted pixel data.
fn complete_png(data: &[u8]) -> bool {
    if data.get(8..16) != Some(b"\0\0\0\x0dIHDR") {
        return false;
    }
    let number = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().expect("four bytes")));
    let (mut pos, mut has_pixels) = (8, false);
    while let Some(size) = number(pos) {
        let end = pos + 8 + size as usize;
        let (Some(chunk), Some(sum)) = (data.get(pos + 4..end), number(end)) else { return false };
        if crc32fast::hash(chunk) != sum {
            return false;
        }
        match &chunk[..4] {
            b"IDAT" if size > 0 => has_pixels = true,
            b"IEND" => return has_pixels && size == 0,
            _ => {}
        }
        pos = end + 4;
    }
    false
}

/// A screenshot can have a valid signature while still being written. This checks the framing, not the pixels.
fn looks_complete(data: &[u8]) -> bool {
    match image_mime(data) {
        "image/png" => complete_png(data),
        "image/jpeg" => find(data, b"\xff\xda", 0).is_some_and(|scan| find(data, b"\xff\xd9", scan + 8).is_some()),
        "image/gif" => find(data, b"\x2c", 13).is_some_and(|frame| find(data, b"\0;", frame + 11).is_some()),
        "image/webp" => {
            let end = 8 + u32::from_le_bytes(data[4..8].try_into().expect("four bytes")) as usize;
            20 < end && end <= data.len() && matches!(&data[12..16], b"VP8 " | b"VP8L" | b"VP8X")
        }
        _ => false,
    }
}

fn read(path: &Path, limit: u64) -> Result<Vec<u8>, Reason> {
    // Pipes and devices can block a model call indefinitely; only regular files are attachments.
    if !path.is_file() {
        return Err("image does not exist or is not a regular file.".into());
    }
    let mut data = vec![];
    std::fs::File::open(path).and_then(|f| f.take(limit + 1).read_to_end(&mut data)).map_err(os_reason)?;
    if data.len() as u64 > limit {
        return Err("image is too large.".into());
    }
    if !looks_complete(&data) {
        return Err("not a supported PNG, JPEG, GIF or WEBP image.".into());
    }
    Ok(data)
}

fn unquote(text: &str) -> Result<String, Reason> {
    let raw = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(raw.len()), 0);
    while i < raw.len() {
        let hex = (raw[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match hex.filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).map(|h| u8::from_str_radix(h, 16)) {
            Some(Ok(byte)) => {
                out.push(byte);
                i += 3;
            }
            _ => {
                out.push(raw[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "the file URL is not valid UTF-8.".into())
}

/// The path of a `file:` URL on this machine.
fn file_url_path(url: &str) -> Result<String, Reason> {
    let rest = &url["file:".len()..];
    let (host, path) = match rest.strip_prefix("//") {
        Some(r) => r.split_at(r.find(['/', '?', '#']).unwrap_or(r.len())),
        None => ("", rest),
    };
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) || !path.starts_with('/') {
        return Err("not a local file URL.".into());
    }
    unquote(path)
}

/// Python's `Path.resolve()`: absolute, without `..` and symbolic links. Unlike `canonicalize` it accepts a path that
/// does not exist, so a missing image is reported as missing.
fn resolve(path: &Path) -> Result<PathBuf, Reason> {
    let parts = |p: &Path| -> Vec<OsString> {
        let kept = p.components().filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir));
        kept.map(|c| c.as_os_str().to_os_string()).collect()
    };
    let mut left: VecDeque<OsString> = parts(&std::path::absolute(path).map_err(os_reason)?).into();
    let (mut out, mut links) = (PathBuf::from("/"), 0);
    while let Some(part) = left.pop_front() {
        if part == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&part);
        let Ok(target) = std::fs::read_link(&next) else {
            out = next;
            continue;
        };
        links += 1;
        if links > 40 {
            return Err("the image path is a loop of symbolic links.".into());
        }
        if target.is_absolute() {
            out = PathBuf::from("/");
        }
        for part in parts(&target).into_iter().rev() {
            left.push_front(part);
        }
    }
    Ok(out)
}

/// The bytes of a local image: a path (relative to `workdir`) or a `file:` URL. Only files in the working directory,
/// the session's `images` folder and the temporary directories are read.
pub fn local_data(raw: &str, workdir: &Path, home: Option<&Path>, limit: u64) -> Result<Vec<u8>, Reason> {
    let is_url = raw.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    let raw = if is_url { file_url_path(raw)? } else { raw.to_string() };
    if raw.contains('\0') {
        return Err("local image path contains a NUL byte.".into());
    }
    let path = match raw.strip_prefix('~') {
        Some("") => util::home_dir(),
        Some(rest) if rest.starts_with('/') => util::home_dir().join(rest.trim_start_matches('/')),
        _ => workdir.join(&raw),
    };
    let path = resolve(&path)?;
    let mut roots = vec![workdir.to_path_buf(), std::env::temp_dir(), PathBuf::from("/tmp")];
    roots.extend(home.map(|h| h.join("images")).filter(|p| !p.is_symlink()));
    let inside = |root: PathBuf| resolve(&root).is_ok_and(|r| path != r && path.starts_with(r));
    if !roots.into_iter().any(inside) {
        return Err("image is outside the working, attachment and temporary directories.".into());
    }
    read(&path, limit)
}

fn store(home: &Path, data: &[u8]) -> Result<String, Reason> {
    let folder = home.join(DIRECTORY);
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists || !folder.is_dir() => return Err(os_reason(e)),
        _ => {}
    }
    if folder.is_symlink() {
        return Err("invalid image storage directory.".into());
    }
    let digest = util::sha_hex(data);
    let target = folder.join(&digest);
    if !target.exists() {
        // Publish a complete snapshot even if a different process opens the conversation during the write.
        util::write_atomic(&target, data).map_err(os_reason)?;
    }
    Ok(format!("{PREFIX}{digest}"))
}

/// Where an image block's picture is, unless the block holds the picture itself.
fn url_of(block: &Map<String, Value>) -> Option<&str> {
    let set = |v: Option<&'_ Value>| util::truthy(v);
    match block.get("type").and_then(Value::as_str)? {
        "image" => {
            if let Some(Value::Object(source)) = block.get("source") {
                let kind = source.get("type").and_then(Value::as_str);
                if kind == Some("base64") && set(source.get("data")) {
                    return None;
                }
                if kind == Some("url") && set(source.get("url")) {
                    return source["url"].as_str();
                }
            }
            block.get("path")?.as_str()
        }
        "image_url" | "input_image" => {
            let mut raw = block.get("image_url");
            while let Some(Value::Object(m)) = raw {
                raw = m.get("url").filter(|u| set(Some(u))).or_else(|| m.get("image_url"));
            }
            raw.filter(|r| set(Some(r))).or_else(|| block.get("path"))?.as_str()
        }
        _ => None,
    }
}

/// `items` with every image that `convert` gives a new address; None when there is none. `convert` answers None for
/// an image to leave as it is, and the reason for one that cannot be sent: a note takes the place of that image only.
/// `inline` also asks it about a picture that a Claude image block holds itself, as a data URL.
fn replace(
    items: &[Value],
    provider: &str,
    inline: bool,
    convert: &mut dyn FnMut(&str) -> Result<Option<String>, Reason>,
) -> Option<Vec<Value>> {
    type Convert<'a> = &'a mut dyn FnMut(&str) -> Result<Option<String>, Reason>;

    fn part(block: &Value, provider: &str, inline: bool, convert: Convert) -> Option<Value> {
        let b = block.as_object()?;
        if b.get("type").and_then(Value::as_str) == Some("tool_result") && b.get("content").is_some_and(Value::is_array)
        {
            return message(block, provider, inline, convert);
        }
        let url = match b.get("source").filter(|s| inline && block["type"] == "image" && s["type"] == "base64") {
            Some(held) => {
                let text = |key: &str| held.get(key).and_then(Value::as_str).unwrap_or("");
                Cow::Owned(format!("data:{};base64,{}", text("media_type"), text("data")))
            }
            None => Cow::Borrowed(url_of(b).filter(|u| !u.is_empty())?),
        };
        let mut out = match convert(&url) {
            Ok(None) => return None,
            Err(reason) => {
                let kind = if provider == RESPONSES { "input_text" } else { "text" };
                json!({"type": kind, "text": format!("[harness] image not sent: {reason}")})
            }
            Ok(Some(value)) => {
                let mut detail = b.get("detail");
                if let Some(Value::Object(raw)) = b.get("image_url") {
                    detail = raw.get("detail").or(detail);
                }
                let detail = detail.filter(|d| matches!(d.as_str(), Some("auto" | "low" | "high")));
                if provider == ANTHROPIC {
                    let source = match super::providers::data_url(&value) {
                        Some((mime, data)) => json!({"type": "base64", "media_type": mime, "data": data}),
                        None => json!({"type": "url", "url": value}),
                    };
                    json!({"type": "image", "source": source})
                } else if provider == RESPONSES {
                    let mut image = json!({"type": "input_image", "image_url": value});
                    if let Some(d) = detail {
                        image["detail"] = d.clone();
                    }
                    return Some(image);
                } else {
                    let mut image = json!({"url": value});
                    if let Some(d) = detail {
                        image["detail"] = d.clone();
                    }
                    json!({"type": "image_url", "image_url": image})
                }
            }
        };
        if let Some(cache) = b.get("cache_control") {
            out["cache_control"] = cache.clone();
        }
        Some(out)
    }

    fn message(item: &Value, provider: &str, inline: bool, convert: Convert) -> Option<Value> {
        let old = item["content"].as_array()?;
        let new: Vec<Option<Value>> = old.iter().map(|b| part(b, provider, inline, &mut *convert)).collect();
        if new.iter().all(Option::is_none) {
            return None;
        }
        let content = old.iter().zip(new).map(|(old, new)| new.unwrap_or_else(|| old.clone())).collect();
        let mut out = item.clone();
        out["content"] = Value::Array(content);
        Some(out)
    }

    // Never interpret a path in free text, an assistant response, or a tool's arguments as an attachment.
    let from_user = |m: &Value| m.get("role").and_then(Value::as_str) == Some("user") && m["content"].is_array();
    let mut out: Option<Vec<Value>> = None;
    for (i, m) in items.iter().enumerate() {
        if let Some(new) = from_user(m).then(|| message(m, provider, inline, &mut *convert)).flatten() {
            out.get_or_insert_with(|| items.to_vec())[i] = new;
        }
    }
    out
}

/// The transcript with its local images copied into the session and named by their content; None when it has none.
pub fn capture(items: &[Value], provider: &str, cfg: &Map<String, Value>, home: &Path) -> Option<Vec<Value>> {
    replace(items, provider, false, &mut |url| freeze(url, cfg, home))
}

/// One message just written, with its attachments stored in the session as well: the picture itself is in no file that
/// repeats the message.
pub fn capture_attached(item: Value, provider: &str, cfg: &Map<String, Value>, home: &Path) -> Value {
    let kept = replace(std::slice::from_ref(&item), provider, true, &mut |url| {
        let Some((_, b64)) = url.strip_prefix("data:image/").and_then(|rest| rest.split_once(";base64,")) else {
            return freeze(url, cfg, home);
        };
        let data = base64::engine::general_purpose::STANDARD.decode(b64).ok();
        match data.filter(|d| d.len() as u64 <= MAX_BYTES && looks_complete(d)) {
            Some(data) => store(home, &data).map(Some),
            None => Err("invalid or oversized image attachment.".into()),
        }
    });
    kept.and_then(|mut items| items.pop()).unwrap_or(item)
}

/// The name of the session's own copy of a local image; None for an address that is not local.
fn freeze(url: &str, cfg: &Map<String, Value>, home: &Path) -> Result<Option<String>, Reason> {
    static SCHEME: OnceLock<Regex> = OnceLock::new();
    let scheme = SCHEME.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").expect("valid regex"));
    let workdir = cfg.get("workdir").and_then(Value::as_str).filter(|w| !w.is_empty()).unwrap_or("/app");
    let cap = cfg.get("image_max_bytes").and_then(Value::as_i64).filter(|n| *n > 0);
    let limit = cap.map_or(MAX_BYTES, |n| MAX_BYTES.min(n as u64));
    let local = url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    if !local && scheme.is_match(url) {
        return Ok(None);
    }
    store(home, &local_data(url, Path::new(workdir), Some(home), limit)?).map(Some)
}

/// The transcript as a request carries it: each snapshot's bytes in place of its name.
pub fn outgoing<'a>(items: &'a [Value], provider: &str, home: &Path) -> Cow<'a, [Value]> {
    let mut encoded: HashMap<String, String> = HashMap::new();
    let expanded = replace(items, provider, false, &mut |url| {
        let Some(digest) = url.strip_prefix(PREFIX) else { return Ok(None) };
        if let Some(known) = encoded.get(url) {
            return Ok(Some(known.clone()));
        }
        let folder = home.join(DIRECTORY);
        let path = folder.join(digest);
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if digest.len() != 64 || !digest.bytes().all(hex) || folder.is_symlink() || path.is_symlink() {
            return Err("invalid image snapshot.".into());
        }
        let data = read(&path, MAX_BYTES)?;
        if util::sha_hex(&data) != digest {
            return Err("image snapshot has changed.".into());
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        let value = format!("data:{};base64,{b64}", image_mime(&data));
        encoded.insert(url.to_string(), value.clone());
        Ok(Some(value))
    });
    expanded.map_or(Cow::Borrowed(items), Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x04\0\0\0\x04\x08\x02\0\0\0\x26\x93\x09\x29\
        \0\0\0\x10IDATx\x9cc\xf8\xcf\xc0\0G\x0c\xc4q\0\xae\x93\x0f\xf1\xd0_#\x9e\0\0\0\0IEND\xaeB`\x82";

    #[test]
    fn file_urls_name_files_of_this_machine_only() {
        assert_eq!(file_url_path("file:///tmp/a%20b.png").unwrap(), "/tmp/a b.png");
        assert_eq!(file_url_path("FILE://LOCALHOST/tmp/a%231.png#top").unwrap(), "/tmp/a#1.png");
        assert_eq!(file_url_path("file:/tmp/a.png?x=1").unwrap(), "/tmp/a.png");
        assert_eq!(file_url_path("file:///tmp/100%").unwrap(), "/tmp/100%");
        for bad in ["file://host/a.png", "file:a.png", "file://", "file:///%ff.png"] {
            assert!(file_url_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn links_and_dots_do_not_lead_out_of_the_allowed_folders() {
        // not under the temporary directory, which is allowed itself
        let base = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/target")).unwrap();
        let (work, home) = (base.path().join("work"), base.path().join("home"));
        std::fs::create_dir_all(home.join("images")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        for p in ["secret.png", "work/in.png", "home/images/pasted.png"] {
            std::fs::write(base.path().join(p), PNG).unwrap();
        }
        std::os::unix::fs::symlink(base.path().join("secret.png"), work.join("link.png")).unwrap();
        std::os::unix::fs::symlink("loop.png", work.join("loop.png")).unwrap();
        let get = |p: &str| local_data(p, &work, Some(&home), MAX_BYTES);
        assert_eq!(get("in.png").unwrap(), PNG);
        assert_eq!(get("../work/./in.png").unwrap(), PNG);
        assert_eq!(get(&home.join("images/pasted.png").to_string_lossy()).unwrap(), PNG);
        let outside = "image is outside the working, attachment and temporary directories.";
        for bad in ["../secret.png", "link.png", "."] {
            assert_eq!(get(bad).unwrap_err(), outside, "{bad}");
        }
        assert!(get("loop.png").is_err());
        assert_eq!(get("a\0b").unwrap_err(), "local image path contains a NUL byte.");
        assert_eq!(get("gone.png").unwrap_err(), "image does not exist or is not a regular file.");
        assert_eq!(local_data("in.png", &work, None, 3).unwrap_err(), "image is too large.");
        // an images folder that is itself a link is no attachment folder
        std::fs::rename(home.join("images"), base.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(base.path().join("elsewhere"), home.join("images")).unwrap();
        assert_eq!(get(&home.join("images/pasted.png").to_string_lossy()).unwrap_err(), outside);
    }

    /// Each API's own image block: a picture it holds becomes the session's copy, and goes out as it was.
    #[test]
    fn an_attached_picture_is_kept_once_and_sent_as_it_was() {
        use super::super::{images::image_part, providers};
        let home = tempfile::tempdir().unwrap();
        let name = format!("{PREFIX}{}", util::sha_hex(PNG));
        for provider in [ANTHROPIC, RESPONSES, "openai-chat"] {
            let api = providers::get(Some(provider)).unwrap();
            let text = json!({"type": "input_text", "text": "look"});
            let item = api.user(&[text.clone(), image_part(PNG).unwrap()]);
            let kept = capture_attached(item.clone(), provider, &Map::new(), home.path());
            assert!(kept.to_string().contains(&name) && !kept.to_string().contains("base64"), "{kept}");
            assert_eq!(outgoing(&[kept], provider, home.path())[..], [item]);
            // one that is cut short is left out with the reason, and its neighbours stay
            let broken = api.user(&[text.clone(), image_part(&PNG[..40]).unwrap()]);
            let kept = capture_attached(broken, provider, &Map::new(), home.path())["content"].clone();
            assert_eq!(kept[0]["text"], "look");
            assert_eq!(kept[1]["text"], "[harness] image not sent: invalid or oversized image attachment.");
            let plain = api.user(&[text]);
            assert_eq!(capture_attached(plain.clone(), provider, &Map::new(), home.path()), plain);
        }
        assert_eq!(std::fs::read_dir(home.path().join(DIRECTORY)).unwrap().count(), 1);
    }

    #[test]
    fn a_transcript_without_local_images_is_not_copied() {
        let home = tempfile::tempdir().unwrap();
        let items = vec![
            json!({"role": "user", "content": "file:///tmp/a.png"}),
            json!({"role": "assistant", "content": [{"type": "image_url", "image_url": "/tmp/a.png"}]}),
            json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,x"}},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "x"}}]}),
        ];
        assert!(capture(&items, "openai-chat", &Map::new(), home.path()).is_none());
        assert!(matches!(outgoing(&items, "openai-chat", home.path()), Cow::Borrowed(_)));
    }
}
