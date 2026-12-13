// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `QJsonDocument::toJson()` (Qt 6 `qjsonwriter.cpp`) over `serde_json`
//! values.
//!
//! The v2 metadata signature covers JSON that every client re-serialises
//! after parsing, so the bytes must be Qt's: object keys sorted in UTF-16
//! order, compact form without spaces, the indented form with four spaces
//! and `"key": value`, strings escaped like Qt (`\"`, `\\`, `\b \f \n \r
//! \t`, other control characters as lowercase `\u00xx`, everything else raw
//! UTF-8, `/` not escaped), integers as integers and doubles in their
//! shortest form, integral doubles without a fraction (`2.0` → `2`).

use serde_json::Value;

/// `toJson(QJsonDocument::Compact)`.
pub fn to_compact(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0, true);
    out
}

/// `toJson(QJsonDocument::Indented)` (the default `toJson()`): a document
/// ends with a newline.
pub fn to_indented(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0, false);
    out.push('\n');
    out
}

fn indent(out: &mut String, level: usize) {
    for _ in 0..level * 4 {
        out.push(' ');
    }
}

fn write_value(out: &mut String, value: &Value, level: usize, compact: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(out, n),
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            out.push_str(if compact { "[" } else { "[\n" });
            for (i, item) in items.iter().enumerate() {
                if !compact {
                    indent(out, level + 1);
                }
                write_value(out, item, level + 1, compact);
                if i + 1 < items.len() {
                    out.push_str(if compact { "," } else { ",\n" });
                } else if !compact {
                    out.push('\n');
                }
            }
            if !compact {
                indent(out, level);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push_str(if compact { "{" } else { "{\n" });
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            for (i, key) in keys.iter().enumerate() {
                if !compact {
                    indent(out, level + 1);
                }
                write_string(out, key);
                out.push_str(if compact { ":" } else { ": " });
                write_value(out, &map[key.as_str()], level + 1, compact);
                if i + 1 < keys.len() {
                    out.push_str(if compact { "," } else { ",\n" });
                } else if !compact {
                    out.push('\n');
                }
            }
            if !compact {
                indent(out, level);
            }
            out.push('}');
        }
    }
}

fn write_number(out: &mut String, n: &serde_json::Number) {
    if let Some(i) = n.as_i64() {
        out.push_str(&i.to_string());
    } else if let Some(u) = n.as_u64() {
        // Qt stores integers as qint64; larger ones become doubles.
        write_double(out, u as f64);
    } else if let Some(f) = n.as_f64() {
        write_double(out, f);
    }
}

fn write_double(out: &mut String, d: f64) {
    if !d.is_finite() {
        out.push_str("null");
    } else if d.fract() == 0.0 && d.abs() < 18_446_744_073_709_551_616.0 {
        // convertDoubleTo(|d|, quint64) succeeds: 'f' with the shortest
        // representation, i.e. the integer digits.
        if d < 0.0 {
            out.push('-');
        }
        out.push_str(&format!("{}", d.abs() as u64));
    } else {
        out.push_str(&qt_shortest_g(d));
    }
}

/// `QByteArray::number(d, 'g', QLocale::FloatingPointShortest)`: the
/// shortest round-trip digits, in exponent form when the decimal exponent is
/// below -4 or at least the number of digits (C `%g` rule), exponent with
/// a sign and at least two digits.
fn qt_shortest_g(d: f64) -> String {
    let e = format!("{d:e}"); // shortest round-trip digits: "1.2345e-7"
    let (mantissa, exp) = e.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let precision = digits.len() as i32;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if exp < -4 || exp >= precision.max(1) {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exp.abs()));
    } else if exp < 0 {
        out.push_str("0.");
        for _ in 0..(-exp - 1) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let int_len = (exp + 1) as usize;
        out.push_str(&digits[..int_len.min(digits.len())]);
        if digits.len() > int_len {
            out.push('.');
            out.push_str(&digits[int_len..]);
        }
    }
    out
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_sorts_keys_and_escapes_like_qt() {
        let v = json!({"b": 1, "a": [true, null, "x/y\n\u{1}é"], "c": {"z": 2.0, "y": 1.2}});
        assert_eq!(
            to_compact(&v),
            "{\"a\":[true,null,\"x/y\\n\\u0001é\"],\"b\":1,\"c\":{\"y\":1.2,\"z\":2}}"
        );
    }

    #[test]
    fn indented_matches_qt_layout() {
        let v = json!({"metadata": {"nonce": "n"}, "users": [{"userId": "u"}], "empty": {}, "list": []});
        assert_eq!(
            to_indented(&v),
            "{\n    \"empty\": {\n    },\n    \"list\": [\n    ],\n    \"metadata\": {\n        \"nonce\": \"n\"\n    },\n    \"users\": [\n        {\n            \"userId\": \"u\"\n        }\n    ]\n}\n"
        );
    }

    #[test]
    fn doubles_use_qt_shortest_form() {
        let s = |d: f64| {
            let mut o = String::new();
            write_double(&mut o, d);
            o
        };
        assert_eq!(s(1.2), "1.2");
        assert_eq!(s(2.0), "2");
        assert_eq!(s(-3.0), "-3");
        assert_eq!(s(0.5), "0.5");
        assert_eq!(s(0.0001), "0.0001");
        assert_eq!(s(0.00001), "1e-05");
        assert_eq!(s(1.5e300), "1.5e+300");
    }

    #[test]
    fn utf16_key_order() {
        // U+10000 (surrogates D800 DC00) sorts before U+FF5E in UTF-16, after it
        // in UTF-8 (F0.. vs EF..).
        let v = json!({"\u{10000}": 1, "\u{ff5e}": 2});
        assert_eq!(to_compact(&v), "{\"\u{10000}\":1,\"\u{ff5e}\":2}");
    }
}
