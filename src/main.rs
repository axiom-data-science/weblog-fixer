//! weblog-fixer — Fix or remove nginx JSON weblog entries with invalid escape sequences.

use std::io::{self, Read, Write};

use chrono::DateTime;
use clap::Parser;

/// Fix weblogs from nginx containing invalid JSON escape sequences such as \x22.
///
/// Reads a stream of JSON objects from stdin and writes corrected JSON to stdout,
/// one object per line. By default, invalid \xNN sequences are replaced with their
/// correct JSON equivalents. With --remove, entries containing bad escapes are dropped.
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Print diagnostic messages for skipped or unfixable entries to stderr
    #[arg(short, long)]
    verbose: bool,

    /// Drop entries containing invalid escape sequences instead of fixing them
    #[arg(short, long)]
    remove: bool,

    /// Output in Combined Log Format instead of JSON
    #[arg(short, long)]
    combine: bool,
}

// ── Hex escape helpers ────────────────────────────────────────────────────────

/// Find the byte offset of the first `\xNN` escape sequence in `s`.
fn find_hex_escape(s: &str) -> Option<usize> {
    s.as_bytes().windows(4).position(|w| {
        w[0] == b'\\'
            && w[1] == b'x'
            && w[2].is_ascii_hexdigit()
            && w[3].is_ascii_hexdigit()
    })
}

/// Return `true` if `s` contains at least one `\xNN` sequence.
fn has_hex_escapes(s: &str) -> bool {
    find_hex_escape(s).is_some()
}

/// Replace all `\xNN` escape sequences in `s` with valid JSON escape sequences.
fn fix_hex_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut remaining = s;
    while let Some(pos) = find_hex_escape(remaining) {
        out.push_str(&remaining[..pos]);
        let byte_val = u8::from_str_radix(&remaining[pos + 2..pos + 4], 16).unwrap();
        push_json_escape(&mut out, byte_val);
        remaining = &remaining[pos + 4..];
    }
    out.push_str(remaining);
    out
}

/// Push the valid JSON escape representation of `byte` into `out`.
fn push_json_escape(out: &mut String, byte: u8) {
    match byte {
        b'"' => out.push_str("\\\""),
        b'\\' => out.push_str("\\\\"),
        b'\n' => out.push_str("\\n"),
        b'\r' => out.push_str("\\r"),
        b'\t' => out.push_str("\\t"),
        0x08 => out.push_str("\\b"),
        0x0c => out.push_str("\\f"),
        0x20..=0x7e => out.push(byte as char),
        _ => out.push_str(&format!("\\u{:04x}", byte)),
    }
}

// ── JSON object iterator ──────────────────────────────────────────────────────

/// Iterate over top-level JSON objects `{...}` within `input`.
///
/// Handles nested objects and strings correctly, including `\xNN` within strings
/// (treated as a backslash-escape, consuming the following `x`).
fn iter_json_objects(input: &str) -> JsonObjectIter<'_> {
    JsonObjectIter { input, pos: 0 }
}

struct JsonObjectIter<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Iterator for JsonObjectIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();
        let len = bytes.len();

        // Advance to the next '{'
        while self.pos < len && bytes[self.pos] != b'{' {
            self.pos += 1;
        }
        if self.pos >= len {
            return None;
        }

        let start = self.pos;
        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut escape = false;

        while self.pos < len {
            let b = bytes[self.pos];
            if escape {
                escape = false;
            } else if in_string {
                match b {
                    b'\\' => escape = true,
                    b'"' => in_string = false,
                    _ => {}
                }
            } else {
                match b {
                    b'"' => in_string = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            self.pos += 1;
                            return Some(&self.input[start..self.pos]);
                        }
                    }
                    _ => {}
                }
            }
            self.pos += 1;
        }

        None // Unterminated object — silently skip
    }
}

// ── Combined Log Format ───────────────────────────────────────────────────────

/// Return the string or number value of `val` as a `String`, or `None` for other types.
fn val_as_string(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Format a parsed JSON log entry as a Combined Log Format line.
///
/// Returns `None` if any required field is absent or the timestamp can't be parsed.
fn to_combined_log_format(val: &serde_json::Value) -> Option<String> {
    let remote_addr = val_as_string(&val["remote_addr"])?;
    let time_str = val["time_iso8601"].as_str()?;
    let request_method = val_as_string(&val["request_method"])?;
    let request_uri = val_as_string(&val["request_uri"])?;
    let status = val_as_string(&val["status"])?;
    let body_bytes_sent = val_as_string(&val["body_bytes_sent"])?;
    let http_referer = val_as_string(&val["http_referer"]).unwrap_or_else(|| "-".to_string());
    let http_user_agent =
        val_as_string(&val["http_user_agent"]).unwrap_or_else(|| "-".to_string());

    let dt = DateTime::parse_from_rfc3339(time_str).ok()?;
    let time_formatted = dt.format("%d/%b/%Y:%H:%M:%S %z").to_string();

    Some(format!(
        r#"{remote_addr} - - [{time_formatted}] "{request_method} {request_uri} HTTP/1.1" {status} {body_bytes_sent} "{http_referer}" "{http_user_agent}""#
    ))
}

// ── Entry point ───────────────────────────────────────────────────────────────

fn main() {
    let args = Args::parse();

    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .expect("failed to read stdin");

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for obj_str in iter_json_objects(&input) {
        // Apply hex escape policy
        if args.remove && has_hex_escapes(obj_str) {
            if args.verbose {
                eprintln!("removed: {obj_str}");
            }
            continue;
        }

        let candidate = if !args.remove && has_hex_escapes(obj_str) {
            fix_hex_escapes(obj_str)
        } else {
            obj_str.to_string()
        };

        // In remove mode without --combine we trust the entry is valid JSON; skip parsing.
        if args.remove && !args.combine {
            writeln!(out, "{candidate}").unwrap();
            continue;
        }

        // Parse for validation (fix mode) and/or CLF formatting (--combine).
        match serde_json::from_str::<serde_json::Value>(&candidate) {
            Ok(val) => {
                if args.combine {
                    match to_combined_log_format(&val) {
                        Some(line) => writeln!(out, "{line}").unwrap(),
                        None if args.verbose => {
                            eprintln!("skipped: missing required fields in {obj_str}")
                        }
                        None => {}
                    }
                } else {
                    writeln!(out, "{candidate}").unwrap();
                }
            }
            Err(_) => {
                if args.verbose {
                    eprintln!("unfixable: {obj_str}");
                }
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_quote_escape() {
        assert_eq!(
            fix_hex_escapes(r#"{"key":"charset=\x22utf-8\x22"}"#),
            r#"{"key":"charset=\"utf-8\""}"#,
        );
    }

    #[test]
    fn fix_is_valid_json_after_fix() {
        let input =
            r#"{"sent_http_content_type":"text/javascript; charset=\x22utf-8\x22"}"#;
        let val: serde_json::Value =
            serde_json::from_str(&fix_hex_escapes(input)).expect("should parse");
        assert_eq!(
            val["sent_http_content_type"],
            r#"text/javascript; charset="utf-8""#
        );
    }

    #[test]
    fn fix_passthrough_clean() {
        let input = r#"{"key":"value"}"#;
        assert_eq!(fix_hex_escapes(input), input);
    }

    #[test]
    fn fix_newline_escape() {
        assert_eq!(fix_hex_escapes(r#"\x0a"#), r#"\n"#);
    }

    #[test]
    fn fix_control_char() {
        assert_eq!(fix_hex_escapes(r#"\x01"#), r#"\u0001"#);
    }

    #[test]
    fn fix_backslash_escape() {
        assert_eq!(fix_hex_escapes(r#"\x5c"#), r#"\\"#);
    }

    #[test]
    fn has_hex_true() {
        assert!(has_hex_escapes(r#"value\x22"#));
    }

    #[test]
    fn has_hex_false() {
        assert!(!has_hex_escapes(r#"{"key":"value"}"#));
    }

    #[test]
    fn split_single_object() {
        let objs: Vec<_> = iter_json_objects(r#"{"a":1}"#).collect();
        assert_eq!(objs, [r#"{"a":1}"#]);
    }

    #[test]
    fn split_multiple_objects() {
        let objs: Vec<_> = iter_json_objects(r#"{"a":1}{"b":2}"#).collect();
        assert_eq!(objs, [r#"{"a":1}"#, r#"{"b":2}"#]);
    }

    #[test]
    fn split_newline_separated() {
        let objs: Vec<_> = iter_json_objects("{\"a\":1}\n{\"b\":2}\n").collect();
        assert_eq!(objs, [r#"{"a":1}"#, r#"{"b":2}"#]);
    }

    #[test]
    fn split_braces_inside_string_not_counted() {
        let objs: Vec<_> = iter_json_objects(r#"{"key":"{}"}"#).collect();
        assert_eq!(objs, [r#"{"key":"{}"}"#]);
    }

    #[test]
    fn split_escaped_quote_does_not_end_string() {
        let objs: Vec<_> = iter_json_objects(r#"{"key":"va\"lue"}"#).collect();
        assert_eq!(objs, [r#"{"key":"va\"lue"}"#]);
    }

    #[test]
    fn split_nginx_entry_with_hex_escape() {
        let input = r#"{"body_bytes_sent":257849,"sent_http_content_type":"text/javascript; charset=\x22utf-8\x22","status":"200"}"#;
        let objs: Vec<_> = iter_json_objects(input).collect();
        assert_eq!(objs, [input]);
    }

    #[test]
    fn full_nginx_entry_round_trip() {
        let input = r#"{"body_bytes_sent":257849,"content_type":"-","http_host":"app.smartfin.axds.co","http_referer":"-","http_user_agent":"Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:139.0) Gecko/20100101 Firefox/139.0","scheme":"https","request_uri":"/static/smartfin_dashboard/main.16ba878769ea.js","remote_addr":"153.33.99.34","request_method":"GET","request_time":0.055,"sent_http_content_type":"text/javascript; charset=\x22utf-8\x22","status":"200","time_iso8601":"2026-03-02T00:13:27+00:00","upstream_addr":"10.2.10.10:50235","upstream_response_time":"0.005"}"#;
        let objs: Vec<_> = iter_json_objects(input).collect();
        assert_eq!(objs.len(), 1);
        let fixed = fix_hex_escapes(objs[0]);
        let val: serde_json::Value = serde_json::from_str(&fixed).expect("should parse");
        assert_eq!(
            val["sent_http_content_type"],
            r#"text/javascript; charset="utf-8""#
        );
    }

    #[test]
    fn combine_log_format() {
        let input = r#"{"body_bytes_sent":257849,"http_referer":"-","http_user_agent":"Mozilla/5.0 Firefox/139.0","request_uri":"/static/main.js","remote_addr":"153.33.99.34","request_method":"GET","status":"200","time_iso8601":"2026-03-02T00:13:27+00:00"}"#;
        let val: serde_json::Value = serde_json::from_str(input).unwrap();
        let line = to_combined_log_format(&val).unwrap();
        assert_eq!(
            line,
            r#"153.33.99.34 - - [02/Mar/2026:00:13:27 +0000] "GET /static/main.js HTTP/1.1" 200 257849 "-" "Mozilla/5.0 Firefox/139.0""#
        );
    }

    #[test]
    fn combine_log_format_with_hex_fix() {
        let input = r#"{"body_bytes_sent":257849,"http_referer":"-","http_user_agent":"Mozilla/5.0","request_uri":"/main.js","remote_addr":"153.33.99.34","request_method":"GET","sent_http_content_type":"text/javascript; charset=\x22utf-8\x22","status":"200","time_iso8601":"2026-03-02T00:13:27+00:00"}"#;
        let fixed = fix_hex_escapes(input);
        let val: serde_json::Value = serde_json::from_str(&fixed).unwrap();
        let line = to_combined_log_format(&val).unwrap();
        assert!(line.starts_with("153.33.99.34 - - [02/Mar/2026:00:13:27 +0000]"));
    }
}
