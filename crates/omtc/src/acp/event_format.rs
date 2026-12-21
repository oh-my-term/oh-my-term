use super::*;

pub(super) fn enforce_wire_event_budget(mut ev: Value, max_bytes: usize) -> Value {
    let cur_len = serde_json::to_vec(&ev).map(|b| b.len()).unwrap_or(0);
    if cur_len <= max_bytes {
        return ev;
    }
    if let Some(obj) = ev.as_object_mut() {
        // First cap raw_input / raw_output to 16 KiB each
        for key in ["raw_input", "raw_output"] {
            if let Some(val) = obj.get_mut(key) {
                let s = serde_json::to_string(val).unwrap_or_default();
                if s.len() > 16 * 1024 {
                    *val = Value::String(truncate_str(&s, 16 * 1024));
                }
            }
        }
        // Shrink content items progressively if still oversized
        if serde_json::to_vec(&*obj).map(|b| b.len()).unwrap_or(0) > max_bytes
            && let Some(Value::Array(items)) = obj.get_mut("content")
        {
            items.truncate(MAX_CONTENT_ITEMS);
            let per_item = (max_bytes / 2) / items.len().max(1);
            for item in items.iter_mut() {
                if let Some(io) = item.as_object_mut() {
                    for field in ["text", "old_text", "new_text"] {
                        if let Some(Value::String(s)) = io.get_mut(field)
                            && s.len() > per_item / 2
                        {
                            *s = truncate_str(s, per_item / 2);
                        }
                    }
                }
            }
        }
        // Final backstop: drop raw_output / truncate content if still over budget
        if serde_json::to_vec(&*obj).map(|b| b.len()).unwrap_or(0) > max_bytes {
            obj.insert("raw_output".into(), Value::String("[truncated]".into()));
            obj.insert("raw_input".into(), Value::String("[truncated]".into()));
            if let Some(Value::Array(items)) = obj.get_mut("content") {
                items.truncate(2);
                for item in items.iter_mut() {
                    if let Some(io) = item.as_object_mut() {
                        for field in ["text", "old_text", "new_text"] {
                            if let Some(Value::String(s)) = io.get_mut(field) {
                                *s = truncate_str(s, 32 * 1024);
                            }
                        }
                    }
                }
            }
        }
        // Final backstop: drop large arrays/fields so NO event can ever exceed `max_bytes`.
        if serde_json::to_vec(&*obj).map(|b| b.len()).unwrap_or(0) > max_bytes {
            for arr_key in ["config_options", "commands", "entries", "locations"] {
                if let Some(Value::Array(items)) = obj.get_mut(arr_key) {
                    items.truncate(16);
                }
            }
            if let Some(Value::Array(opts)) = obj.get_mut("options") {
                opts.truncate(8);
                for opt in opts.iter_mut() {
                    if let Some(oo) = opt.as_object_mut()
                        && let Some(Value::String(name)) = oo.get_mut("name")
                        && name.len() > 256
                    {
                        *name = truncate_str(name, 256);
                    }
                }
            }
        }
        if serde_json::to_vec(&*obj).map(|b| b.len()).unwrap_or(0) > max_bytes {
            let ev_type = obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            if ev_type == "permission_request" {
                let req_id = obj
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = truncate_str(
                    obj.get("title").and_then(Value::as_str).unwrap_or("Tool approval requested"),
                    256,
                );
                let opts: Vec<Value> = obj
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(8)
                            .filter_map(|o| {
                                let oid = o.get("option_id")?.as_str()?;
                                let name = truncate_str(o.get("name").and_then(Value::as_str).unwrap_or(oid), 128);
                                let kind = o.get("kind").and_then(Value::as_str).unwrap_or("allow_once");
                                Some(json!({ "option_id": oid, "name": name, "kind": kind }))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return json!({
                    "type": "permission_request",
                    "request_id": req_id,
                    "title": title,
                    "options": opts,
                    "truncated": true,
                });
            }
            return json!({
                "type": ev_type,
                "truncated": true,
                "message": "ACP event exceeded maximum transport frame size",
            });
        }
    }
    ev
}

pub(super) fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…\n[truncated]", &s[..end])
}

pub(super) fn truncate_json_value(val: Option<&Value>) -> Value {
    let Some(v) = val else {
        return Value::Null;
    };
    if v.is_null() {
        return Value::Null;
    }
    let s = serde_json::to_string(v).unwrap_or_default();
    if s.len() <= MAX_TEXT_FIELD_BYTES {
        return v.clone();
    }
    Value::String(truncate_str(&s, MAX_TEXT_FIELD_BYTES))
}

pub(super) fn extract_content_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(t) = c.get("text").and_then(Value::as_str) {
        return t.to_string();
    }
    if let Some(inner) = c.get("content") {
        return extract_content_text(Some(inner));
    }
    String::new()
}

pub(super) fn normalize_locations(val: Option<&Value>) -> Vec<Value> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(MAX_LOCATIONS)
        .filter_map(|loc| {
            let path = loc.get("path")?.as_str()?;
            let line = loc.get("line").and_then(Value::as_u64);
            Some(json!({ "path": truncate_str(path, 1024), "line": line }))
        })
        .collect()
}

pub(super) fn normalize_tool_content(val: Option<&Value>) -> Vec<Value> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_CONTENT_ITEMS) {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        match item_type {
            "diff" => {
                let path = item.get("path").and_then(Value::as_str).unwrap_or("");
                let old_text = item
                    .get("oldText")
                    .or_else(|| item.get("old_text"))
                    .and_then(Value::as_str)
                    .map(|s| truncate_str(s, MAX_TEXT_FIELD_BYTES));
                let new_text = item
                    .get("newText")
                    .or_else(|| item.get("new_text"))
                    .and_then(Value::as_str)
                    .map(|s| truncate_str(s, MAX_TEXT_FIELD_BYTES))
                    .unwrap_or_default();
                out.push(json!({
                    "type": "diff",
                    "path": truncate_str(path, 1024),
                    "old_text": old_text,
                    "new_text": new_text,
                }));
            }
            "content" => {
                let text = extract_content_text(item.get("content"));
                if !text.is_empty() {
                    out.push(json!({
                        "type": "text",
                        "text": truncate_str(&text, MAX_TEXT_FIELD_BYTES),
                    }));
                }
            }
            "text" => {
                let text = extract_content_text(Some(item));
                if !text.is_empty() {
                    out.push(json!({
                        "type": "text",
                        "text": truncate_str(&text, MAX_TEXT_FIELD_BYTES),
                    }));
                }
            }
            "terminal" => {
                let tid = item
                    .get("terminalId")
                    .or_else(|| item.get("terminal_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                out.push(json!({
                    "type": "terminal",
                    "terminal_id": tid,
                }));
            }
            _ => {}
        }
    }
    out
}

pub(super) fn normalize_tool_call_event(event_type: &str, turn_id: &str, update: &Value) -> Value {
    let tool_call_id = update
        .get("toolCallId")
        .or_else(|| update.get("tool_call_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .map(|s| truncate_str(s, 1024));
    let kind = update.get("kind").and_then(Value::as_str);
    let status = update.get("status").and_then(Value::as_str);
    let locations = normalize_locations(update.get("locations"));
    let raw_input = truncate_json_value(
        update
            .get("rawInput")
            .or_else(|| update.get("raw_input")),
    );
    let raw_output = truncate_json_value(
        update
            .get("rawOutput")
            .or_else(|| update.get("raw_output")),
    );
    let content = normalize_tool_content(update.get("content"));

    json!({
        "type": event_type,
        "turn_id": turn_id,
        "tool_call_id": tool_call_id,
        "title": title,
        "kind": kind,
        "status": status,
        "locations": locations,
        "raw_input": raw_input,
        "raw_output": raw_output,
        "content": content,
    })
}
