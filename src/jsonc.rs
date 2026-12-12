#![allow(dead_code)]
use serde_json::{Map, Value};

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas outside string literals
/// so JSONC files (VS Code, Zed, OpenCode) parse cleanly with `serde_json`.
pub fn strip_jsonc(input: &str) -> String {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut no_comments = String::with_capacity(len);
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;

    while i < len {
        let b = bytes[i];
        if in_str {
            let ch = input[i..].chars().next().unwrap();
            no_comments.push(ch);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if b == b'"' {
            in_str = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        no_comments.push(ch);
        i += ch.len_utf8();
    }

    // Second pass: remove trailing commas before `}` or `]` outside strings.
    let nb = no_comments.as_bytes();
    let nlen = nb.len();
    let mut out = String::with_capacity(nlen);
    let mut j = 0;
    in_str = false;
    esc = false;

    while j < nlen {
        let b = nb[j];
        if in_str {
            let ch = no_comments[j..].chars().next().unwrap();
            out.push(ch);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            j += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < nlen && matches!(nb[k], b' ' | b'\t' | b'\r' | b'\n') {
                k += 1;
            }
            if k < nlen && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        let ch = no_comments[j..].chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }

    out
}

pub fn parse_jsonc(input: &str) -> Result<Value, String> {
    let clean = strip_jsonc(input);
    serde_json::from_str::<Value>(&clean).map_err(|e| format!("Invalid JSON/JSONC: {e}"))
}

#[derive(Debug, Clone)]
struct ObjectMember {
    key: String,
    key_start: usize,
    val_start: usize,
    val_end: usize,
    comma_pos: Option<usize>,
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    loop {
        while i < len && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        break;
    }
    i
}

fn parse_string_end(bytes: &[u8], start: usize) -> Result<usize, String> {
    if start >= bytes.len() || bytes[start] != b'"' {
        return Err("Expected string literal".into());
    }
    let mut i = start + 1;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else if b == b'"' {
            return Ok(i + 1);
        }
        i += 1;
    }
    Err("Unterminated string literal".into())
}

fn skip_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    let i = skip_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return Err("Unexpected end of JSONC value".into());
    }
    match bytes[i] {
        b'"' => parse_string_end(bytes, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut pos = i;
            while pos < bytes.len() {
                pos = skip_ws_and_comments(bytes, pos);
                if pos >= bytes.len() {
                    break;
                }
                match bytes[pos] {
                    b'"' => pos = parse_string_end(bytes, pos)?,
                    b'{' | b'[' => {
                        depth += 1;
                        pos += 1;
                    }
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        pos += 1;
                        if depth == 0 {
                            return Ok(pos);
                        }
                    }
                    _ => pos += 1,
                }
            }
            Err("Unterminated object or array".into())
        }
        _ => {
            let mut pos = i;
            while pos < bytes.len()
                && !matches!(bytes[pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            {
                pos += 1;
            }
            if pos == i {
                return Err("Invalid JSONC token".into());
            }
            Ok(pos)
        }
    }
}

fn scan_object_members(raw: &str, open_brace: usize) -> Result<(usize, Vec<ObjectMember>), String> {
    let bytes = raw.as_bytes();
    if open_brace >= bytes.len() || bytes[open_brace] != b'{' {
        return Err("Expected '{'".into());
    }
    let mut members = Vec::new();
    let mut pos = skip_ws_and_comments(bytes, open_brace + 1);

    while pos < bytes.len() {
        if bytes[pos] == b'}' {
            return Ok((pos, members));
        }
        if bytes[pos] != b'"' {
            return Err(format!("Expected object key at byte {pos}"));
        }
        let key_start = pos;
        let key_end = parse_string_end(bytes, key_start)?;
        let key: String = serde_json::from_str(&raw[key_start..key_end])
            .map_err(|e| format!("Invalid key string: {e}"))?;

        pos = skip_ws_and_comments(bytes, key_end);
        if pos >= bytes.len() || bytes[pos] != b':' {
            return Err(format!("Expected ':' after key '{key}'"));
        }
        let val_start = skip_ws_and_comments(bytes, pos + 1);
        let val_end = skip_value(bytes, val_start)?;

        let after_val = skip_ws_and_comments(bytes, val_end);
        let (comma_pos, next_pos) = if after_val < bytes.len() && bytes[after_val] == b',' {
            (Some(after_val), skip_ws_and_comments(bytes, after_val + 1))
        } else {
            (None, after_val)
        };

        members.push(ObjectMember {
            key,
            key_start,
            val_start,
            val_end,
            comma_pos,
        });
        pos = next_pos;
    }

    Err("Unterminated JSONC object".into())
}

fn detect_newline(raw: &str) -> &'static str {
    if raw.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn line_indent_at(raw: &str, pos: usize) -> String {
    let line_start = raw[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let prefix = &raw[line_start..pos];
    prefix
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

fn format_indented_value(val: &Value, base_indent: &str, nl: &str) -> Result<String, String> {
    let pretty = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    let mut out = String::with_capacity(pretty.len() + 64);
    for (idx, line) in pretty.lines().enumerate() {
        if idx > 0 {
            out.push_str(nl);
            out.push_str(base_indent);
        }
        out.push_str(line);
    }
    Ok(out)
}

fn wrap_nested_value(remaining_path: &[&str], key: &str, value: &Value) -> Value {
    let mut cur = value.clone();
    let mut leaf = Map::new();
    leaf.insert(key.to_string(), cur);
    cur = Value::Object(leaf);
    for seg in remaining_path.iter().rev() {
        let mut parent = Map::new();
        parent.insert((*seg).to_string(), cur);
        cur = Value::Object(parent);
    }
    cur
}

fn insert_entry_into_object(
    raw: &str,
    open_brace: usize,
    close_brace: usize,
    members: &[ObjectMember],
    key: &str,
    value: &Value,
    nl: &str,
) -> Result<String, String> {
    let key_json = serde_json::to_string(key).map_err(|e| e.to_string())?;
    let parent_indent = line_indent_at(raw, close_brace);
    let member_indent = members
        .last()
        .map(|m| line_indent_at(raw, m.key_start))
        .filter(|s| !s.is_empty() || parent_indent.is_empty())
        .unwrap_or_else(|| format!("{parent_indent}  "));
    let formatted_val = format_indented_value(value, &member_indent, nl)?;

    // Determine exact insertion position just before the closing brace's line indentation.
    let close_line_start = raw[..close_brace].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let close_prefix_ws_only = raw[close_line_start..close_brace]
        .chars()
        .all(|c| c == ' ' || c == '\t');
    let insert_pos = if close_prefix_ws_only && close_line_start > open_brace {
        close_line_start
    } else {
        close_brace
    };

    let mut out = String::with_capacity(raw.len() + formatted_val.len() + 64);
    if let Some(last) = members.last() {
        if last.comma_pos.is_some() {
            out.push_str(&raw[..insert_pos]);
        } else {
            // Splice comma immediately after the last member's value, preserving any trailing inline comment.
            out.push_str(&raw[..last.val_end]);
            out.push(',');
            out.push_str(&raw[last.val_end..insert_pos]);
        }
        if !out.ends_with('\n') {
            out.push_str(nl);
        }
        out.push_str(&member_indent);
        out.push_str(&key_json);
        out.push_str(": ");
        out.push_str(&formatted_val);
        out.push_str(nl);
        if insert_pos == close_brace {
            out.push_str(&parent_indent);
        }
        out.push_str(&raw[insert_pos..]);
    } else {
        // Empty object (may still contain comments inside).
        let between = &raw[open_brace + 1..close_brace];
        if between.trim().is_empty() {
            out.push_str(&raw[..open_brace + 1]);
            out.push_str(nl);
            out.push_str(&member_indent);
            out.push_str(&key_json);
            out.push_str(": ");
            out.push_str(&formatted_val);
            out.push_str(nl);
            out.push_str(&parent_indent);
            out.push_str(&raw[close_brace..]);
        } else {
            out.push_str(&raw[..insert_pos]);
            if !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(&member_indent);
            out.push_str(&key_json);
            out.push_str(": ");
            out.push_str(&formatted_val);
            out.push_str(nl);
            if insert_pos == close_brace {
                out.push_str(&parent_indent);
            }
            out.push_str(&raw[insert_pos..]);
        }
    }

    Ok(out)
}

/// Surgically inserts or updates `parent_path -> key = value` inside a JSON or JSONC file
/// while preserving all comments, whitespace, ordering, and sibling entries untouched.
pub fn upsert_nested_object_entry(
    raw: &str,
    parent_path: &[&str],
    key: &str,
    value: &Value,
) -> Result<String, String> {
    let has_bom = raw.starts_with('\u{FEFF}');
    let body = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let nl = detect_newline(body);

    if body.trim().is_empty() {
        let root_val = wrap_nested_value(parent_path, key, value);
        let mut s = serde_json::to_string_pretty(&root_val).map_err(|e| e.to_string())?;
        if nl == "\r\n" {
            s = s.replace('\n', "\r\n");
        }
        s.push_str(nl);
        return Ok(if has_bom { format!("\u{FEFF}{s}") } else { s });
    }

    // Verify existing file parses cleanly before splicing.
    let _ = parse_jsonc(body)?;

    let bytes = body.as_bytes();
    let mut cur_open = skip_ws_and_comments(bytes, 0);
    if cur_open >= bytes.len() || bytes[cur_open] != b'{' {
        return Err("Root JSON/JSONC document must be an object".into());
    }

    let result_body = 'splice: {
        for (depth, &seg) in parent_path.iter().enumerate() {
            let (close_brace, members) = scan_object_members(body, cur_open)?;
            if let Some(m) = members.iter().find(|m| m.key == seg) {
                if m.val_start < bytes.len() && bytes[m.val_start] == b'{' {
                    cur_open = m.val_start;
                } else {
                    // Existing non-object value at intermediate path; replace with nested object.
                    let wrapped = wrap_nested_value(&parent_path[depth + 1..], key, value);
                    let indent = line_indent_at(body, m.key_start);
                    let formatted = format_indented_value(&wrapped, &indent, nl)?;
                    let mut out = String::with_capacity(body.len() + formatted.len());
                    out.push_str(&body[..m.val_start]);
                    out.push_str(&formatted);
                    out.push_str(&body[m.val_end..]);
                    break 'splice out;
                }
            } else {
                // Missing intermediate parent: insert wrapped subtree into current object.
                let wrapped = wrap_nested_value(&parent_path[depth + 1..], key, value);
                break 'splice insert_entry_into_object(
                    body,
                    cur_open,
                    close_brace,
                    &members,
                    seg,
                    &wrapped,
                    nl,
                )?;
            }
        }

        let (close_brace, members) = scan_object_members(body, cur_open)?;
        if let Some(m) = members.iter().find(|m| m.key == key) {
            let indent = line_indent_at(body, m.key_start);
            let formatted = format_indented_value(value, &indent, nl)?;
            let mut out = String::with_capacity(body.len() + formatted.len());
            out.push_str(&body[..m.val_start]);
            out.push_str(&formatted);
            out.push_str(&body[m.val_end..]);
            out
        } else {
            insert_entry_into_object(body, cur_open, close_brace, &members, key, value, nl)?
        }
    };

    // Always validate resulting document before returning.
    let _ = parse_jsonc(&result_body)?;
    Ok(if has_bom {
        format!("\u{FEFF}{result_body}")
    } else {
        result_body
    })
}

/// Surgically removes ONLY `parent_path -> key` from a JSON/JSONC object while keeping all comments
/// and sibling entries untouched. Returns `Ok(None)` if the key was not present.
pub fn remove_nested_object_entry(
    raw: &str,
    parent_path: &[&str],
    key: &str,
) -> Result<Option<String>, String> {
    let has_bom = raw.starts_with('\u{FEFF}');
    let body = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    if body.trim().is_empty() {
        return Ok(None);
    }
    let _ = parse_jsonc(body)?;

    let bytes = body.as_bytes();
    let mut cur_open = skip_ws_and_comments(bytes, 0);
    if cur_open >= bytes.len() || bytes[cur_open] != b'{' {
        return Ok(None);
    }

    for &seg in parent_path {
        let (_close, members) = scan_object_members(body, cur_open)?;
        let Some(m) = members.iter().find(|m| m.key == seg) else {
            return Ok(None);
        };
        if m.val_start >= bytes.len() || bytes[m.val_start] != b'{' {
            return Ok(None);
        }
        cur_open = m.val_start;
    }

    let (_close, members) = scan_object_members(body, cur_open)?;
    let Some(idx) = members.iter().position(|m| m.key == key) else {
        return Ok(None);
    };
    let target = &members[idx];

    // Expand deletion start to the beginning of the key's line if only whitespace precedes it.
    let key_line_start = body[..target.key_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let del_start = if body[key_line_start..target.key_start]
        .chars()
        .all(|c| c == ' ' || c == '\t')
        && key_line_start > cur_open
    {
        key_line_start
    } else {
        target.key_start
    };

    // Expand deletion end past optional trailing comma and its trailing newline (if line ends cleanly).
    let mut del_end = target.comma_pos.map(|c| c + 1).unwrap_or(target.val_end);
    let mut scan = del_end;
    while scan < bytes.len() && matches!(bytes[scan], b' ' | b'\t') {
        scan += 1;
    }
    if scan < bytes.len() && bytes[scan] == b'\r' {
        scan += 1;
    }
    if scan < bytes.len() && bytes[scan] == b'\n' {
        del_end = scan + 1;
    }

    let mut out = String::with_capacity(body.len());
    // If removing the last member (which had no comma) and there is a previous member with a comma,
    // drop the previous member's comma so strict JSON parsers remain happy.
    if target.comma_pos.is_none() && idx > 0 {
        if let Some(prev_comma) = members[idx - 1].comma_pos {
            out.push_str(&body[..prev_comma]);
            out.push_str(&body[prev_comma + 1..del_start]);
            out.push_str(&body[del_end..]);
        } else {
            out.push_str(&body[..del_start]);
            out.push_str(&body[del_end..]);
        }
    } else {
        out.push_str(&body[..del_start]);
        out.push_str(&body[del_end..]);
    }

    let _ = parse_jsonc(&out)?;
    Ok(Some(if has_bom {
        format!("\u{FEFF}{out}")
    } else {
        out
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jsonc_upsert_preserves_comments_and_siblings() {
        let sample = r#"{
  // Keep user comment intact
  "providers": {
    "basalt": {
      "url": "http://127.0.0.1:8080/v1" /* inline comment */
    }
  }
}
"#;
        let added = upsert_nested_object_entry(
            sample,
            &["providers"],
            "strata",
            &json!({"url": "http://127.0.0.1:8081/v1", "models": ["a", "b"]}),
        )
        .expect("insert strata");
        assert!(added.contains("// Keep user comment intact"));
        assert!(added.contains("/* inline comment */"));
        assert!(added.contains("\"basalt\""));
        let parsed = parse_jsonc(&added).expect("valid jsonc");
        assert_eq!(parsed["providers"]["basalt"]["url"], "http://127.0.0.1:8080/v1");
        assert_eq!(parsed["providers"]["strata"]["url"], "http://127.0.0.1:8081/v1");

        // Update existing strata key in-place
        let updated = upsert_nested_object_entry(
            &added,
            &["providers"],
            "strata",
            &json!({"url": "http://127.0.0.1:8082/v1"}),
        )
        .expect("update strata");
        assert!(updated.contains("// Keep user comment intact"));
        let parsed2 = parse_jsonc(&updated).expect("valid updated");
        assert_eq!(parsed2["providers"]["strata"]["url"], "http://127.0.0.1:8082/v1");
        assert_eq!(parsed2["providers"]["basalt"]["url"], "http://127.0.0.1:8080/v1");

        // Remove strata cleanly without harming basalt or comments
        let removed = remove_nested_object_entry(&updated, &["providers"], "strata")
            .expect("remove strata")
            .expect("was present");
        assert!(removed.contains("// Keep user comment intact"));
        assert!(removed.contains("/* inline comment */"));
        let parsed3 = parse_jsonc(&removed).expect("valid after remove");
        assert!(parsed3["providers"].get("strata").is_none());
        assert_eq!(parsed3["providers"]["basalt"]["url"], "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn jsonc_creates_missing_parent_path_and_handles_trailing_commas() {
        let sample = r#"{
  "theme": "dark",
  // trailing comma below
  "editor.fontSize": 14,
}
"#;
        let out = upsert_nested_object_entry(
            sample,
            &["language_models", "openai_compatible"],
            "strata-local",
            &json!({"api_url": "http://127.0.0.1:8081/v1"}),
        )
        .expect("nested insert");
        assert!(out.contains("// trailing comma below"));
        let v = parse_jsonc(&out).expect("parse nested");
        assert_eq!(
            v["language_models"]["openai_compatible"]["strata-local"]["api_url"],
            "http://127.0.0.1:8081/v1"
        );
        assert_eq!(v["editor.fontSize"], 14);
    }
}
