//! JSON text exactly as Python's `json.dumps` writes it.
//!
//! The Python Freehand compares sha256 hashes of files it wrote (transcript.json against meta.json) and of requests
//! (the call trace). A session is shared between the Python and the Rust versions only when both write the same bytes,
//! so the separators, the string escapes and the float format follow CPython's `json` module.

use serde_json::Value;
use std::fmt::Write;

/// How a value is laid out: Python's `indent`, `separators` and `ensure_ascii`.
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub indent: Option<usize>,
    pub item_sep: &'static str,
    pub key_sep: &'static str,
    pub ensure_ascii: bool,
}

/// `json.dumps(v)`: separators ", " and ": ", non-ASCII escaped.
pub const DEFAULT: Style = Style { indent: None, item_sep: ", ", key_sep: ": ", ensure_ascii: true };
/// `json.dumps(v, ensure_ascii=False)`.
pub const UNICODE: Style = Style { indent: None, item_sep: ", ", key_sep: ": ", ensure_ascii: false };
/// `json.dumps(v, ensure_ascii=False, separators=(",", ":"))`: the call trace.
pub const COMPACT: Style = Style { indent: None, item_sep: ",", key_sep: ":", ensure_ascii: false };
/// `json.dumps(v, indent=1, ensure_ascii=False)`: transcript.json, meta.json, config.json.
pub const FILE: Style = Style { indent: Some(1), item_sep: ",", key_sep: ": ", ensure_ascii: false };
/// `json.dumps(v, indent=1)`: files Python writes with the default ensure_ascii (auth.json, session.json).
pub const FILE_ASCII: Style = Style { indent: Some(1), item_sep: ",", key_sep: ": ", ensure_ascii: true };

pub fn dumps(v: &Value) -> String {
    to_string(v, DEFAULT)
}

pub fn to_string(v: &Value, style: Style) -> String {
    let mut out = String::new();
    write_value(&mut out, v, style, 0);
    out
}

fn newline(out: &mut String, style: Style, level: usize) {
    if let Some(n) = style.indent {
        out.push('\n');
        for _ in 0..n * level {
            out.push(' ');
        }
    }
}

fn write_value(out: &mut String, v: &Value, style: Style, level: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = n.as_u64() {
                let _ = write!(out, "{u}");
            } else {
                out.push_str(&float_repr(n.as_f64().unwrap_or(0.0)));
            }
        }
        Value::String(s) => write_str(out, s, style.ensure_ascii),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_sep);
                }
                newline(out, style, level + 1);
                write_value(out, x, style, level + 1);
            }
            newline(out, style, level);
            out.push(']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_sep);
                }
                newline(out, style, level + 1);
                write_str(out, k, style.ensure_ascii);
                out.push_str(style.key_sep);
                write_value(out, x, style, level + 1);
            }
            newline(out, style, level);
            out.push('}');
        }
    }
}

/// A JSON string as CPython writes it: `ESCAPE` (ensure_ascii=False) or `ESCAPE_ASCII` (everything outside space..~).
pub fn write_str(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if ensure_ascii && (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{:04x}", unit);
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `repr(float)`: the shortest digits that read back as the same float, in fixed notation from 1e-4 up to 1e16 and in
/// exponent notation (`1e-05`, `1.5e+16`) outside it.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    // Rust's LowerExp gives the shortest round-trip digits, the same digits CPython's repr uses.
    let sci = format!("{:e}", f);
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if !(-4..16).contains(&exp) {
        let (head, tail) = digits.split_at(1);
        let m = if tail.is_empty() { head.to_string() } else { format!("{head}.{tail}") };
        let es = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{m}e{es}{:02}", exp.abs());
    }
    let point = exp + 1; // digits before the decimal point
    let body = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), digits)
    } else if (point as usize) >= digits.len() {
        format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
    } else {
        let (a, b) = digits.split_at(point as usize);
        format!("{a}.{b}")
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_match_python_repr() {
        let cases = [
            (0.1, "0.1"),
            (1.0, "1.0"),
            (100.0, "100.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (123456789012345.6, "123456789012345.6"),
            (-2.5, "-2.5"),
            (0.0, "0.0"),
            #[allow(clippy::approx_constant)] // the literal itself is the test: repr(3.14159)
            (3.14159, "3.14159"),
            (1e22, "1e+22"),
        ];
        for (f, want) in cases {
            assert_eq!(float_repr(f), want, "repr({f})");
        }
    }

    #[test]
    fn default_separators_and_ascii_escapes() {
        let v = json!({"a": [1, 2.5, "é"], "b": {}, "c": [], "d": null, "e": "x\"\\\n\u{1}"});
        assert_eq!(dumps(&v), r#"{"a": [1, 2.5, "\u00e9"], "b": {}, "c": [], "d": null, "e": "x\"\\\n\u0001"}"#);
    }

    #[test]
    fn astral_characters_become_surrogate_pairs() {
        assert_eq!(dumps(&json!("😀")), r#""\ud83d\ude00""#);
        assert_eq!(to_string(&json!("😀"), UNICODE), "\"😀\"");
        // DEL is escaped only with ensure_ascii
        assert_eq!(dumps(&json!("\u{7f}")), r#""\u007f""#);
        assert_eq!(to_string(&json!("\u{7f}"), UNICODE), "\"\u{7f}\"");
    }

    #[test]
    fn indent_one_matches_python_files() {
        let v = json!({"items": [{"role": "user", "content": []}], "n": 1});
        let want = "{\n \"items\": [\n  {\n   \"role\": \"user\",\n   \"content\": []\n  }\n ],\n \"n\": 1\n}";
        assert_eq!(to_string(&v, FILE), want);
    }

    #[test]
    fn compact_style() {
        assert_eq!(to_string(&json!({"h": "x", "v": [1, {"a": true}]}), COMPACT), r#"{"h":"x","v":[1,{"a":true}]}"#);
    }
}
