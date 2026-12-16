//! 既存データとバイト単位で互換な JSON の読み書き。
//!
//! 現行の Python は `json.dump(ensure_ascii=False, indent=2)` で `event.json` を書く。
//! 同じ書式で出力すれば、Rust が書き手になっても内容が変わらない限りファイルの
//! バイト列が変わらず、差分・同期・ハッシュに影響しない。ハッシュ（`event_uid`・
//! `content_hash`）用の正規形は `json.dumps(sort_keys=True, separators=(",", ":"))` と同じ。

use serde_json::{Number, Value};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

/// ファイルの書式。読み込み時に検出し、保存時に同じ書式で書く。
///
/// `circle_master.json` は Python のテキストモード書き込みで CRLF・末尾改行なし、
/// `event.json` は LF・末尾改行ありで保存されている。両方を維持する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonStyle {
    pub line_ending: LineEnding,
    pub trailing_newline: bool,
}

impl JsonStyle {
    /// `event.json`（原子的書込み。LF・末尾に改行 1 つ）。
    pub const EVENT: Self = Self {
        line_ending: LineEnding::Lf,
        trailing_newline: true,
    };
    /// 新規作成する `circle_master.json`（現行の Python と同じ CRLF・末尾改行なし）。
    pub const CIRCLE_MASTER: Self = Self {
        line_ending: LineEnding::CrLf,
        trailing_newline: false,
    };

    /// 既存ファイルの書式を検出する。構造上の改行は常に `\n` か `\r\n` のどちらかで、
    /// 文字列内の改行は `\n` にエスケープされているので、生の改行の有無で判定できる。
    pub fn detect(bytes: &[u8]) -> Self {
        let crlf = bytes.windows(2).any(|pair| pair == b"\r\n");
        let trailing = bytes.last() == Some(&b'\n');
        Self {
            line_ending: if crlf {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            },
            trailing_newline: trailing,
        }
    }
}

/// UTF-8 の JSON を読む。BOM は Python の `json.loads` と同じく拒否する。
pub fn parse_bytes(bytes: &[u8]) -> CoreResult<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| CoreError::InvalidDocument(format!("UTF-8 ではありません: {error}")))?;
    serde_json::from_str(text).map_err(|error| CoreError::InvalidDocument(error.to_string()))
}

/// `json.dump(ensure_ascii=False, indent=2)` と同じバイト列を作る。
pub fn to_pretty_bytes(value: &Value, style: JsonStyle) -> Vec<u8> {
    let mut out = String::with_capacity(4096);
    write_pretty(&mut out, value, 0);
    if style.trailing_newline {
        out.push('\n');
    }
    match style.line_ending {
        LineEnding::Lf => out.into_bytes(),
        // 構造上の改行だけが生の `\n` で、文字列内は `\\n` なので単純置換で足りる。
        LineEnding::CrLf => out.replace('\n', "\r\n").into_bytes(),
    }
}

/// `json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=False)` と同じ正規形。
pub fn to_canonical_bytes(value: &Value) -> Vec<u8> {
    let mut out = String::with_capacity(1024);
    write_canonical(&mut out, value);
    out.into_bytes()
}

/// Python の `repr(float)` と同じ表記。Rust の `Debug` と指数表記へ切り替える境界
/// （1e16 以上・1e-4 未満）は同じで、指数部の書式だけが違う（`1e+16` / `1e-05`）。
pub fn python_float_repr(value: f64) -> String {
    let text = format!("{value:?}");
    match text.split_once('e') {
        None => text,
        Some((mantissa, exponent)) => {
            let (sign, digits) = match exponent.strip_prefix('-') {
                Some(rest) => ('-', rest),
                None => ('+', exponent),
            };
            format!("{mantissa}e{sign}{digits:0>2}")
        }
    }
}

fn number_text(number: &Number) -> String {
    if let Some(value) = number.as_i64() {
        value.to_string()
    } else if let Some(value) = number.as_u64() {
        value.to_string()
    } else {
        number.as_f64().map(python_float_repr).unwrap_or_default()
    }
}

fn write_string(out: &mut String, text: &str) {
    // serde_json の文字列エスケープは Python の ensure_ascii=False と同じ
    // （制御文字・引用符・バックスラッシュのみ。非 ASCII と DEL はそのまま）。
    match serde_json::to_string(text) {
        Ok(escaped) => out.push_str(&escaped),
        Err(_) => out.push_str("\"\""),
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn write_pretty(out: &mut String, value: &Value, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                push_indent(out, level + 1);
                write_pretty(out, item, level + 1);
            }
            out.push('\n');
            push_indent(out, level);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                push_indent(out, level + 1);
                write_string(out, key);
                out.push_str(": ");
                write_pretty(out, item, level + 1);
            }
            out.push('\n');
            push_indent(out, level);
            out.push('}');
        }
    }
}

fn write_canonical(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            // Python は文字列キーをコードポイント順に並べる。UTF-8 のバイト順と一致する。
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_canonical(out, item);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn float_repr_matches_python() {
        // いずれも CPython 3 の repr(float) の出力。
        assert_eq!(python_float_repr(1.0), "1.0");
        assert_eq!(python_float_repr(0.5), "0.5");
        assert_eq!(python_float_repr(0.0001), "0.0001");
        assert_eq!(python_float_repr(0.00001), "1e-05");
        assert_eq!(python_float_repr(1.5e-7), "1.5e-07");
        assert_eq!(python_float_repr(1e15), "1000000000000000.0");
        assert_eq!(python_float_repr(1e16), "1e+16");
        assert_eq!(
            python_float_repr(1.2345678901234568e17),
            "1.2345678901234568e+17"
        );
        assert_eq!(python_float_repr(1e22), "1e+22");
        assert_eq!(python_float_repr(-0.0), "-0.0");
        assert_eq!(python_float_repr(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(python_float_repr(1e-100), "1e-100");
    }

    #[test]
    fn pretty_output_matches_python_json_dump() {
        // Python: json.dumps(v, ensure_ascii=False, indent=2)
        let value = json!({
            "名前": "ことのは\u{7f}\"\\\n\t\u{1}",
            "empty_list": [],
            "empty_map": {},
            "nested": {"a": [1, 2.5, null, true], "b": {}},
            "ratio": 0.00001,
        });
        let expected = "{\n  \"名前\": \"ことのは\u{7f}\\\"\\\\\\n\\t\\u0001\",\n  \"empty_list\": [],\n  \"empty_map\": {},\n  \"nested\": {\n    \"a\": [\n      1,\n      2.5,\n      null,\n      true\n    ],\n    \"b\": {}\n  },\n  \"ratio\": 1e-05\n}";
        let bytes = to_pretty_bytes(
            &value,
            JsonStyle {
                line_ending: LineEnding::Lf,
                trailing_newline: false,
            },
        );
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
    }

    #[test]
    fn pretty_output_preserves_key_order() {
        let value: Value = serde_json::from_str(r#"{"z":1,"a":2,"m":{"y":0,"b":1}}"#).unwrap();
        let text = String::from_utf8(to_pretty_bytes(&value, JsonStyle::EVENT)).unwrap();
        let positions: Vec<usize> = ["\"z\"", "\"a\"", "\"m\"", "\"y\"", "\"b\""]
            .iter()
            .map(|needle| text.find(needle).unwrap())
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(text.ends_with("}\n"));
    }

    #[test]
    fn crlf_style_round_trips_without_touching_escaped_newlines() {
        let value = json!({"a": "line1\nline2", "b": [1]});
        let style = JsonStyle {
            line_ending: LineEnding::CrLf,
            trailing_newline: false,
        };
        let bytes = to_pretty_bytes(&value, style);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("\r\n"));
        assert!(text.contains("line1\\nline2"));
        assert!(!text.ends_with('\n'));
        assert_eq!(JsonStyle::detect(&bytes), style);
        assert_eq!(parse_bytes(&bytes).unwrap(), value);
    }

    #[test]
    fn canonical_output_matches_python_sort_keys() {
        // Python: json.dumps(v, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        let value = json!({"b": [1, {"z": 0.5, "a": "あ"}], "a": null, "é": 1, "B": 2});
        let text = String::from_utf8(to_canonical_bytes(&value)).unwrap();
        assert_eq!(
            text,
            "{\"B\":2,\"a\":null,\"b\":[1,{\"a\":\"あ\",\"z\":0.5}],\"é\":1}"
        );
    }

    #[test]
    fn rejects_bom_and_invalid_utf8() {
        assert!(parse_bytes(b"\xef\xbb\xbf{}").is_err());
        assert!(parse_bytes(b"{\"a\": \xff}").is_err());
    }
}
