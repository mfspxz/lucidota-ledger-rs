//! Python-`json`-exact serialization over `serde_json::Value`.
//!
//! `ledger.py` writes and prints entries with CPython's `json.dumps`, whose
//! byte output differs from serde_json's defaults in four ways that matter
//! for a byte-identical port:
//!   * default separators are `", "` / `": "` (serde_json is compact);
//!   * `ensure_ascii=True` escapes every char outside 0x20..=0x7E as
//!     `\uXXXX` (astral chars as surrogate pairs, lowercase hex);
//!   * floats render with Python `repr` rules (shortest round-trip digits,
//!     scientific only when decpt <= -4 or decpt > 16, `e+XX` with a sign
//!     and at least two exponent digits, integral floats keep `.0`);
//!   * `sort_keys=True` sorts object keys by Unicode code point at every
//!     depth (Rust `str` byte order == code point order for UTF-8).

use serde_json::Value;
use std::fmt::Write as _;

#[derive(Clone, Copy, Default)]
pub struct DumpsOpts {
    pub sort_keys: bool,
    pub ensure_ascii: bool,
    /// true -> separators (",", ":"); false -> Python defaults (", ", ": ")
    pub compact: bool,
}

/// Python `repr(float)` as emitted by `json.dumps`.
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    // Shortest round-trip digits via Rust's LowerExp ("d.dddde±X" / "de±X").
    // Rust and CPython both emit the correctly-rounded shortest digit string
    // that round-trips, so the digit sequence matches Python's repr digits;
    // only the layout differs, and the layout is rebuilt below by CPython's
    // rules (float_repr_style in Python's pystrtod.c).
    let s = format!("{:e}", f);
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", s.as_str()),
    };
    let (mant, exp_s) = rest.split_once('e').expect("LowerExp always has e");
    let exp: i32 = exp_s.parse().expect("LowerExp exponent");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    debug_assert!(!digits.is_empty());
    // value == 0.<digits> * 10^decpt
    let decpt = exp + 1;
    let ndigits = digits.len() as i32;
    let mut out = String::from(sign);
    if decpt <= -4 || decpt > 16 {
        // Scientific: d[.ddd]e±XX (sign always, >= 2 exponent digits).
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let e = decpt - 1;
        out.push(if e < 0 { '-' } else { '+' });
        let ae = e.abs();
        if ae < 10 {
            out.push('0');
        }
        let _ = write!(out, "{}", ae);
    } else if decpt <= 0 {
        out.push_str("0.");
        for _ in 0..(-decpt) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if decpt >= ndigits {
        out.push_str(&digits);
        for _ in 0..(decpt - ndigits) {
            out.push('0');
        }
        out.push_str(".0");
    } else {
        let d = decpt as usize;
        out.push_str(&digits[..d]);
        out.push('.');
        out.push_str(&digits[d..]);
    }
    out
}

fn escape_into(s: &str, ensure_ascii: bool, out: &mut String) {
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
                for u in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{:04x}", u);
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps(value)` with the given Python options.
pub fn py_dumps(v: &Value, opts: DumpsOpts) -> String {
    let mut out = String::new();
    dump_into(v, &opts, &mut out);
    out
}

fn dump_into(v: &Value, opts: &DumpsOpts, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                let _ = write!(out, "{}", i);
            } else if let Some(u) = n.as_u64() {
                let _ = write!(out, "{}", u);
            } else if let Some(f) = n.as_f64() {
                out.push_str(&py_float_repr(f));
            } else {
                out.push_str("0");
            }
        }
        Value::String(s) => escape_into(s, opts.ensure_ascii, out),
        Value::Array(items) => {
            out.push('[');
            let item_sep = if opts.compact { "," } else { ", " };
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(item_sep);
                }
                dump_into(item, opts, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let item_sep = if opts.compact { "," } else { ", " };
            let key_sep = if opts.compact { ":" } else { ": " };
            if opts.sort_keys {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push_str(item_sep);
                    }
                    escape_into(k, opts.ensure_ascii, out);
                    out.push_str(key_sep);
                    dump_into(&map[*k], opts, out);
                }
            } else {
                for (i, (k, val)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push_str(item_sep);
                    }
                    escape_into(k, opts.ensure_ascii, out);
                    out.push_str(key_sep);
                    dump_into(val, opts, out);
                }
            }
            out.push('}');
        }
    }
}

/// `canonical_id` from ledger.py: sha256 hex of the canonical JSON of the
/// entry with the assigned fields (ts/seq/id) removed — top level only.
pub fn canonical_id(entry: &serde_json::Map<String, Value>) -> String {
    use sha2::{Digest, Sha256};
    let mut content = serde_json::Map::new();
    for (k, v) in entry.iter() {
        if k != "ts" && k != "seq" && k != "id" {
            content.insert(k.clone(), v.clone());
        }
    }
    let blob = py_dumps(
        &Value::Object(content),
        DumpsOpts {
            sort_keys: true,
            ensure_ascii: true,
            compact: true,
        },
    );
    let digest = Sha256::digest(blob.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{:02x}", b);
    }
    hex
}
