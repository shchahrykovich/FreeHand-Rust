//! A model's name as the window shows it: "GPT-6.1 Sol" for gpt-6.1-sol, and the brand icon before it.
//!
//! `label` is the Python page's `modelLabel` (web/app.js); `icon_for` is `modelicons.icon_for`, reading the same
//! bundled index (assets/model-icons.json, from models.dev and the LobeHub icon set, under assets/model-icons.LICENSE).

use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const FAMILIES: &[&str] = &["claude", "gpt", "gemini", "deepseek", "qwen", "kimi", "grok", "llama", "mistral", "glm"];

/// Where the model's own name starts in a gateway's id: "acme-dev-anthropic-claude-opus" at "claude". The page's
/// regular expression has a lookahead (the family is followed by "-", ".", a digit or the end), done here by hand.
fn family_start(name: &str) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    let b = lower.as_bytes();
    let follows = |end: usize| end == b.len() || b[end] == b'-' || b[end] == b'.' || b[end].is_ascii_digit();
    for i in 0..b.len() {
        if !lower.is_char_boundary(i) {
            continue;
        }
        for f in FAMILIES {
            if lower[i..].starts_with(f) && follows(i + f.len()) {
                return Some(i);
            }
        }
        // the page's `o\d`: o3, o4-mini
        if b[i] == b'o' && i + 1 < b.len() && b[i + 1].is_ascii_digit() && follows(i + 2) {
            return Some(i);
        }
    }
    None
}

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

/// A model's name as people say it: "claude-opus-5-5" is "Claude Opus 5.5"; a gateway's prefix and a date go.
pub fn label(id: &str) -> String {
    static DATE: OnceLock<Regex> = OnceLock::new();
    static TAIL: OnceLock<Regex> = OnceLock::new();
    static O: OnceLock<Regex> = OnceLock::new();
    let o = re(r"(?i)^o\d", &O);
    let mut name = id.rsplit('/').next().unwrap_or("").to_string();
    if o.is_match(&name) {
        return name;
    }
    if let Some(i) = family_start(&name) {
        name = name[i..].to_string();
    }
    name = re(r"(?i)-(\d{8}|\d{4}-\d{2}-\d{2}|latest|preview)$", &DATE).replace(&name, "").into_owned();
    let tail = re(r"(^|\D)\d{1,2}$", &TAIL);
    let mut out: Vec<String> = vec![];
    for word in name.split('-').filter(|w| !w.is_empty()) {
        let short_number = word.len() <= 2 && word.chars().all(|c| c.is_ascii_digit());
        match out.last_mut() {
            Some(prev) if short_number && tail.is_match(prev) && !prev.eq_ignore_ascii_case("gpt") => {
                prev.push('.');
                prev.push_str(word);
            }
            _ => out.push(word.to_string()),
        }
    }
    let brand = |w: &str| match w.to_lowercase().as_str() {
        "gpt" => Some("GPT"),
        "glm" => Some("GLM"),
        "deepseek" => Some("DeepSeek"),
        "qwen" => Some("Qwen"),
        _ => None,
    };
    let words: Vec<String> = out
        .iter()
        .enumerate()
        .map(|(i, w)| {
            if i == 0 && o.is_match(w) {
                w.to_lowercase()
            } else if let (0, Some(b)) = (i, brand(w)) {
                b.to_string()
            } else if i > 0 && out[i - 1].eq_ignore_ascii_case("gpt") && w.starts_with(|c: char| c.is_ascii_digit()) {
                w.clone()
            } else {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        })
        .collect();
    let mut text = words.join(" ");
    if text.starts_with("GPT ") && text[4..].starts_with(|c: char| c.is_ascii_digit()) {
        text.replace_range(3..4, "-");
    }
    if text.is_empty() {
        id.to_string()
    } else {
        text
    }
}

/// The bundled index of modelicons.py.
struct Index {
    icons: HashSet<String>,
    sorted: Vec<String>,
    models: HashMap<String, String>,
    families: HashMap<String, String>,
    family_of: HashMap<String, String>,
    heads: HashSet<String>,
    svg: HashMap<String, String>,
}

fn strings(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect())
        .unwrap_or_default()
}

fn list(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let data: Value = serde_json::from_str(include_str!("../../assets/model-icons.json")).unwrap_or(Value::Null);
        let mut sorted = list(&data["icons"]);
        sorted.sort();
        Index {
            icons: sorted.iter().cloned().collect(),
            sorted,
            models: strings(&data["models"]),
            families: strings(&data["families"]),
            family_of: strings(&data["family_of"]),
            heads: list(&data["heads"]).into_iter().collect(),
            svg: strings(&data["svg"]),
        }
    })
}

/// "Claude-Opus-4.5" and "claude_opus_4_5" are one name.
fn norm(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn strip_digits(w: &str) -> &str {
    w.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// A model's own name, without the date, a "latest" or the ":free" a service adds.
fn base(name: &str) -> String {
    static DATED: OnceLock<Regex> = OnceLock::new();
    let dated = re(r"-(\d{8}|\d{4}-\d{2}-\d{2}|\d{4}|latest|preview|free|thinking|exp)$", &DATED);
    let last = name.rsplit('/').next().unwrap_or("");
    let mut n = norm(last.split(':').next().unwrap_or("").trim_start_matches('~'));
    while dated.is_match(&n) {
        n = dated.replace(&n, "").into_owned();
    }
    n
}

fn has_letters(w: &str, n: usize) -> bool {
    let mut run = 0;
    for c in w.chars() {
        run = if c.is_ascii_lowercase() { run + 1 } else { 0 };
        if run >= n {
            return true;
        }
    }
    false
}

/// The icon of a family or maker word: "qwen3" is qwen, "x-ai" xai; *loose* also takes an icon named after it.
fn brand(word: &str, ix: &Index, loose: bool) -> String {
    let word = norm(word);
    let mut tries = vec![
        word.clone(),
        strip_digits(&word).to_string(),
        word.replace('-', ""),
        word.split('-').next().unwrap_or("").to_string(),
    ];
    let shorter: Vec<String> =
        tries.iter().filter(|t| t.ends_with("ai") && t.len() > 4).map(|t| t[..t.len() - 2].to_string()).collect();
    tries.extend(shorter);
    let mut seen = HashSet::new();
    for t in tries.into_iter().filter(|t| !t.is_empty()) {
        if !seen.insert(t.clone()) {
            continue;
        }
        if ix.icons.contains(&format!("{t}-color")) {
            return format!("{t}-color");
        }
        if ix.icons.contains(&t) {
            return t;
        }
    }
    if loose && word.len() >= 4 {
        let stem = word.replace('-', "");
        let starts: Vec<&String> = ix.sorted.iter().filter(|i| i.starts_with(&stem)).collect();
        if let Some(i) = starts.iter().find(|i| i.ends_with("-color")).or(starts.first()) {
            return i.to_string();
        }
    }
    String::new()
}

/// The icon's name for a model's name, or "" when neither source knows it.
pub fn icon_for(model: &str) -> String {
    let ix = index();
    if ix.icons.is_empty() || model.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = model.split('/').collect();
    let hints: Vec<String> = parts[..parts.len() - 1].iter().map(|p| norm(p)).collect();
    let b = base(model);
    let words: Vec<&str> = b.split('-').collect();
    let mut found: Option<(usize, String, String)> = None;
    for i in 0..words.len() {
        let name = words[i..].join("-");
        if let Some(maker) = ix.models.get(&name) {
            found = Some((i, maker.clone(), ix.family_of.get(&name).cloned().unwrap_or_default()));
            break;
        }
        let top = words.len().min(i + 3);
        if let Some(fam) = (i + 1..=top).rev().map(|j| words[i..j].join("-")).find(|f| ix.families.contains_key(f)) {
            found = Some((i, ix.families[&fam].clone(), fam));
            break;
        }
    }
    let named: Vec<&str> = words.iter().copied().filter(|w| ix.heads.contains(strip_digits(w))).collect();
    let Some((at, maker, family)) = found else {
        for w in named.iter().chain(words.iter()) {
            if has_letters(w, 3) {
                let got = brand(w, ix, false);
                if !got.is_empty() {
                    return got;
                }
            }
        }
        return hints.iter().map(|h| brand(h, ix, false)).find(|g| !g.is_empty()).unwrap_or_default();
    };
    let family_head = family.split('-').next().unwrap_or("").to_string();
    let family_maker = ix.families.get(&family).cloned().unwrap_or_default();
    let mut tries: Vec<(String, bool)> = vec![(words[at].to_string(), false)];
    tries.extend(named.iter().map(|w| (w.to_string(), false)));
    tries.push((family_head, false));
    tries.push((family_maker, true));
    tries.push((maker, true));
    tries.extend(hints.iter().map(|h| (h.clone(), true)));
    for (word, loose) in tries {
        if !word.is_empty() && has_letters(&word, 2) {
            let got = brand(&word, ix, loose);
            if !got.is_empty() {
                return got;
            }
        }
    }
    String::new()
}

/// The bundled SVG of an icon. A name ending in "-color" keeps its colours; the others take the text's colour.
pub fn svg(slug: &str) -> Option<&'static str> {
    index().svg.get(slug).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    // expected values: the Python page's modelLabel, run with node on these ids
    #[test]
    fn labels_match_the_python_page() {
        let cases = [
            ("gpt-6.1-sol", "GPT-6.1 Sol"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
            ("claude-opus-4-1-20250805", "Claude Opus 4.1"),
            ("o3", "o3"),
            ("o4-mini", "o4-mini"),
            ("anthropic/claude-sonnet-4.5", "Claude Sonnet 4.5"),
            ("acme-dev-anthropic-claude-opus-5-5", "Claude Opus 5.5"),
            ("gemini-2.5-pro-preview", "Gemini 2.5 Pro"),
            ("deepseek-v3.1", "DeepSeek V3.1"),
            ("qwen3-coder-480b", "Qwen3 Coder 480b"),
            ("kimi-k2-0905", "Kimi K2 0905"),
            ("glm-4.6", "GLM 4.6"),
            ("llama-3.3-70b-versatile", "Llama 3.3 70b Versatile"),
            ("gpt-5-codex", "GPT-5 Codex"),
            ("grok-4-latest", "Grok 4"),
            ("mistral-large-2411", "Mistral Large 2411"),
            ("my-custom-model", "My Custom Model"),
            ("", ""),
        ];
        for (id, want) in cases {
            assert_eq!(label(id), want, "{id}");
        }
    }

    // expected values: Python's modelicons.icon_for on the same bundled index
    #[test]
    fn icons_match_the_python_lookup() {
        let cases = [
            ("gpt-6.1-sol", "openai"),
            ("claude-opus-5-5", "claude-color"),
            ("o3", "openai"),
            ("anthropic/claude-sonnet-4.5", "claude-color"),
            ("acme-dev-anthropic-claude-opus-5-5", "claude-color"),
            ("gemini-2.5-pro-preview", "gemini-color"),
            ("deepseek-v3.1", "deepseek-color"),
            ("qwen3-coder-480b", "qwen-color"),
            ("kimi-k2-0905", "kimi-color"),
            ("glm-4.6", "zai"),
            ("groq/llama-3.3-70b-versatile", "meta-color"),
            ("x-ai/grok-4", "grok"),
            ("mistralai/mistral-large-2411", "mistral-color"),
            ("my-custom-model", ""),
            ("", ""),
            ("openrouter/meta-llama/llama-4-maverick:free", "meta-color"),
        ];
        for (id, want) in cases {
            assert_eq!(icon_for(id), want, "{id}");
        }
        assert!(svg("openai").is_some_and(|s| s.contains("<svg")));
    }
}
