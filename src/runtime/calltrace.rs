//! A lossless record of what the model was sent and what came back, cheap enough to keep for every call.
//!
//! The trace lives outside every directory the model reads or edits (`trace_dir`): it holds the context the model
//! removed. Two files, the same as the Python Freehand writes:
//!
//!   blobs.jsonl      every distinct JSON value once, keyed by the sha256 of its JSON: {"h": ..., "v": ...}
//!   requests.jsonl   per attempt to call the model a request line and then its outcome; per context edit the hashes
//!                    it removed and added; notes such as a streamed reasoning summary.
//!
//! A request is its frame (everything but the item list) with the item list put back under `key`; the list is the
//! first `keep` items of the previous request's list followed by `add`. `sha` is the sha256 of Python's
//! `json.dumps(request)`, so a rebuilt request can be checked.

use crate::pyjson::{self, COMPACT};
use crate::util::{self, round};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};

pub const HOLE: &str = "<items>";

/// Where the trace of a run rooted at `root` goes: beside it, never inside. A Freehand session
/// ($FREEHAND_HOME/sessions/<id>) uses $FREEHAND_HOME/trace/<id>; anything else a hidden sibling, .<name>.trace.
pub fn trace_dir(root: &Path) -> PathBuf {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = root.parent().unwrap_or_else(|| Path::new("/"));
    if parent.file_name().map(|n| n == "sessions").unwrap_or(false) {
        return parent.parent().unwrap_or(parent).join("trace").join(name);
    }
    parent.join(format!(".{name}.trace"))
}

fn sha(text: &str) -> String {
    util::sha_hex(text.as_bytes())
}

/// `items` with a prompt-cache breakpoint on the last content block of each item in `points`.
pub fn mark_cache_points(items: &[Value], points: &[usize]) -> Vec<Value> {
    let mut out = items.to_vec();
    for &i in points {
        if let Some(Value::Array(content)) = out.get_mut(i).and_then(|m| m.get_mut("content")) {
            if let Some(Value::Object(last)) = content.last_mut() {
                last.insert("cache_control".into(), json!({"type": "ephemeral"}));
            }
        }
    }
    out
}

fn ts() -> Value {
    util::float(round(util::now(), 3))
}

pub struct Trace {
    dir: PathBuf,
    blobs: PathBuf,
    requests: PathBuf,
    seen: HashSet<String>,
    n: i64,
    last: Vec<String>,
}

fn lines(path: &Path) -> Vec<Value> {
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return vec![],
    };
    std::io::BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok()) // a line cut by a crash mid-write is skipped
        .collect()
}

fn hashes(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

impl Trace {
    pub fn new(dir: &Path) -> Trace {
        let _ = std::fs::create_dir_all(dir);
        let blobs = dir.join("blobs.jsonl");
        let requests = dir.join("requests.jsonl");
        let mut seen = HashSet::new();
        if let Ok(f) = std::fs::File::open(&blobs) {
            for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
                if line.starts_with("{\"h\":\"") && line.len() >= 70 {
                    seen.insert(line[6..70].to_string());
                }
            }
        }
        let (mut n, mut last) = (0, Vec::new());
        for rec in lines(&requests) {
            if rec.get("kind").and_then(Value::as_str) == Some("request") {
                n = rec.get("n").and_then(Value::as_i64).unwrap_or(n);
                let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                last.truncate(keep);
                last.extend(hashes(rec.get("add")));
            }
        }
        Trace { dir: dir.to_path_buf(), blobs, requests, seen, n, last }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn put(&mut self, value: &Value) -> String {
        let text = pyjson::to_string(value, COMPACT);
        let h = sha(&text);
        if !self.seen.contains(&h) {
            let _ = util::append_line(&self.blobs, &format!("{{\"h\":\"{h}\",\"v\":{text}}}"));
            self.seen.insert(h.clone());
        }
        h
    }

    /// Record a request about to be sent (its items unmarked, `cache_points` beside them); returns its number.
    pub fn request(&mut self, body: &Map<String, Value>, key: &str, turn: i64, cache_points: &[usize]) -> i64 {
        let items: Vec<Value> = body.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let hs: Vec<String> = items.iter().map(|it| self.put(it)).collect();
        let mut keep = 0;
        while keep < hs.len().min(self.last.len()) && hs[keep] == self.last[keep] {
            keep += 1;
        }
        let sent = if cache_points.is_empty() {
            Value::Object(body.clone())
        } else {
            let mut b = body.clone();
            b.insert(key.into(), Value::Array(mark_cache_points(&items, cache_points)));
            Value::Object(b)
        };
        let raw = pyjson::dumps(&sent);
        let frame: Map<String, Value> =
            body.iter().map(|(k, v)| (k.clone(), if k == key { json!(HOLE) } else { v.clone() })).collect();
        let frame_h = self.put(&Value::Object(frame));
        self.n += 1;
        let mut rec = Map::new();
        rec.insert("n".into(), json!(self.n));
        rec.insert("kind".into(), json!("request"));
        rec.insert("ts".into(), ts());
        rec.insert("turn".into(), json!(turn));
        rec.insert("frame".into(), json!(frame_h));
        rec.insert("key".into(), json!(key));
        rec.insert("keep".into(), json!(keep));
        rec.insert("add".into(), json!(hs[keep..].to_vec()));
        rec.insert("items".into(), json!(hs.len()));
        rec.insert("sha".into(), json!(sha(&raw)));
        rec.insert("bytes".into(), json!(raw.len()));
        if !cache_points.is_empty() {
            rec.insert("cache_points".into(), json!(cache_points));
        }
        self.write(Value::Object(rec));
        self.last = hs;
        self.n
    }

    pub fn response(&mut self, n: i64, ok: bool, mut fields: Map<String, Value>) {
        if let Some(Value::Array(out)) = fields.get("output").cloned() {
            let hs: Vec<Value> = out.iter().map(|it| json!(self.put(it))).collect();
            fields.insert("output".into(), Value::Array(hs));
        }
        let mut rec = Map::new();
        rec.insert("n".into(), json!(n));
        rec.insert("kind".into(), json!("response"));
        rec.insert("ts".into(), ts());
        rec.insert("ok".into(), json!(ok));
        rec.extend(fields);
        self.write(Value::Object(rec));
    }

    /// Something else about request n, e.g. a streamed reasoning summary ("summary", text=...).
    pub fn note(&mut self, n: Option<i64>, kind: &str, fields: Map<String, Value>) {
        let mut rec = Map::new();
        rec.insert("n".into(), n.map(Value::from).unwrap_or(Value::Null));
        rec.insert("kind".into(), json!(kind));
        rec.insert("ts".into(), ts());
        rec.extend(fields);
        self.write(Value::Object(rec));
    }

    /// A context edit: the items before it (without this turn's tail) and after it.
    pub fn edit(&mut self, turn: i64, when: &str, old: &[Value], new: &[Value]) {
        let before: Vec<String> = old.iter().map(|it| self.put(it)).collect();
        let after: Vec<String> = new.iter().map(|it| self.put(it)).collect();
        let (ib, ia): (HashSet<&String>, HashSet<&String>) = (before.iter().collect(), after.iter().collect());
        let removed: Vec<&String> = before.iter().filter(|h| !ia.contains(h)).collect();
        let added: Vec<&String> = after.iter().filter(|h| !ib.contains(h)).collect();
        let rec = json!({"kind": "edit", "ts": ts(), "turn": turn, "when": when, "removed": removed,
                         "added": added, "after": after});
        self.write(rec);
    }

    fn write(&self, rec: Value) {
        let _ = util::append_line(&self.requests, &pyjson::to_string(&rec, COMPACT));
    }
}

/// Rebuilds what a run's model calls sent and received, and what its context edits did, from its trace dir.
pub struct Reader {
    pub blobs: std::collections::HashMap<String, Value>,
    pub requests: BTreeMap<i64, Value>,
    pub responses: BTreeMap<i64, Vec<Value>>,
    pub edits: Vec<Value>,
    pub notes: Vec<Value>,
}

impl Reader {
    pub fn new(dir: &Path) -> Reader {
        let mut blobs = std::collections::HashMap::new();
        for rec in lines(&dir.join("blobs.jsonl")) {
            if let (Some(h), Some(v)) = (rec.get("h").and_then(Value::as_str), rec.get("v")) {
                blobs.insert(h.to_string(), v.clone());
            }
        }
        let (mut requests, mut responses, mut edits, mut notes) = (BTreeMap::new(), BTreeMap::new(), vec![], vec![]);
        let mut last: Vec<String> = vec![];
        for mut rec in lines(&dir.join("requests.jsonl")) {
            match rec.get("kind").and_then(Value::as_str) {
                Some("request") => {
                    let keep = rec.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                    last.truncate(keep);
                    last.extend(hashes(rec.get("add")));
                    rec["list"] = json!(last.clone());
                    let n = rec.get("n").and_then(Value::as_i64).unwrap_or(0);
                    requests.insert(n, rec);
                }
                Some("edit") => edits.push(rec),
                Some("response") => {
                    let n = rec.get("n").and_then(Value::as_i64).unwrap_or(0);
                    responses.entry(n).or_insert_with(Vec::new).push(rec);
                }
                _ => notes.push(rec),
            }
        }
        Reader { blobs, requests, responses, edits, notes }
    }

    /// Request n exactly as it was sent.
    pub fn body(&self, n: i64) -> Option<Value> {
        let rec = self.requests.get(&n)?;
        let mut frame = self.blobs.get(rec.get("frame")?.as_str()?)?.as_object()?.clone();
        let items: Vec<Value> = hashes(rec.get("list")).iter().filter_map(|h| self.blobs.get(h).cloned()).collect();
        let points: Vec<usize> = rec
            .get("cache_points")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).map(|x| x as usize).collect())
            .unwrap_or_default();
        frame.insert(rec.get("key")?.as_str()?.to_string(), Value::Array(mark_cache_points(&items, &points)));
        Some(Value::Object(frame))
    }

    pub fn check(&self, n: i64) -> bool {
        match (self.body(n), self.requests.get(&n).and_then(|r| r.get("sha")).and_then(Value::as_str)) {
            (Some(b), Some(want)) => sha(&pyjson::dumps(&b)) == want,
            _ => false,
        }
    }

    pub fn output(&self, n: i64) -> Option<Vec<Value>> {
        for rec in self.responses.get(&n)? {
            if rec.get("ok") == Some(&json!(true)) {
                if let Some(out) = rec.get("output").and_then(Value::as_array) {
                    return Some(
                        out.iter().filter_map(|h| h.as_str().and_then(|h| self.blobs.get(h).cloned())).collect(),
                    );
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_dir_sits_beside_the_session() {
        assert_eq!(trace_dir(Path::new("/h/.freehand/sessions/abc")), PathBuf::from("/h/.freehand/trace/abc"));
        assert_eq!(trace_dir(Path::new("/tmp/run")), PathBuf::from("/tmp/.run.trace"));
    }

    #[test]
    fn requests_rebuild_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = Trace::new(dir.path());
        let mut body = Map::new();
        body.insert("model".into(), json!("m"));
        body.insert("input".into(), json!([{"role": "user", "content": [{"type": "text", "text": "hé"}]}]));
        let n1 = t.request(&body, "input", 1, &[]);
        body["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role": "assistant", "content": [{"type": "text", "text": "x"}]}));
        let n2 = t.request(&body, "input", 2, &[0]);
        t.response(
            n2,
            true,
            serde_json::from_value(json!({"output": [{"a": 1}], "usage": {"input_tokens": 3}})).unwrap(),
        );
        let r = Reader::new(dir.path());
        assert!(r.check(n1) && r.check(n2));
        assert_eq!(r.requests[&n2]["keep"], 1);
        let rebuilt = r.body(n2).unwrap();
        assert_eq!(rebuilt["input"][0]["content"][0]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(r.output(n2).unwrap(), vec![json!({"a": 1})]);
        // a reopened trace continues the numbering and the list
        let mut t2 = Trace::new(dir.path());
        assert_eq!(t2.request(&body, "input", 3, &[]), 3);
        assert_eq!(Reader::new(dir.path()).requests[&3]["keep"], 2);
    }
}
