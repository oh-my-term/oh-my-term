//! Translates OpenAI Chat Completions (`/v1/chat/completions`) requests and
//! replies to/from OpenAI Responses (`/v1/responses`) for Responses-only
//! upstream providers and Chat-Completions-only agents.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::responses_bridge::SseDecoder;

const RESP_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct ChatBridgeRequest {
    pub(crate) body: Vec<u8>,
    pub(crate) model: String,
    pub(crate) stream: bool,
}

pub(crate) fn is_chat_completions_path(raw_target: &str) -> bool {
    let path = raw_target.split('?').next().unwrap_or(raw_target);
    matches!(path, "/v1/chat/completions" | "/chat/completions")
}

/// Detect when an upstream rejects `/v1/chat/completions` because it only
/// supports the OpenAI Responses API (`/v1/responses`).
pub(crate) fn should_fallback_to_responses(status: reqwest::StatusCode, body: &[u8]) -> bool {
    if matches!(status.as_u16(), 404 | 405) {
        return true;
    }
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    text.contains("/v1/responses")
        || text.contains("/responses")
        || text.contains("responses api")
        || text.contains("responses 协议")
        || text.contains("responses 接口")
        || text.contains("responses mode")
        || text.contains("only supports responses")
        || text.contains("use the responses")
}

fn flatten_text_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                if let Some(s) = p.as_str() {
                    Some(s.to_string())
                } else {
                    p.get("text")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn convert_user_content(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) => vec![json!({ "type": "input_text", "text": s })],
        Value::Array(parts) => {
            let mut out = Vec::new();
            for p in parts {
                if let Some(s) = p.as_str() {
                    out.push(json!({ "type": "input_text", "text": s }));
                    continue;
                }
                let kind = p.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "text" | "input_text" => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            out.push(json!({ "type": "input_text", "text": t }));
                        }
                    }
                    "image_url" => {
                        let url_val = p.get("image_url");
                        let (url, detail) = match url_val {
                            Some(Value::String(u)) => (Some(u.as_str()), None),
                            Some(Value::Object(obj)) => (
                                obj.get("url").and_then(Value::as_str),
                                obj.get("detail").and_then(Value::as_str),
                            ),
                            _ => (None, None),
                        };
                        if let Some(u) = url {
                            let mut item = Map::new();
                            item.insert("type".into(), json!("input_image"));
                            item.insert("image_url".into(), json!(u));
                            if let Some(d) = detail {
                                item.insert("detail".into(), json!(d));
                            }
                            out.push(Value::Object(item));
                        }
                    }
                    "input_image" => {
                        out.push(p.clone());
                    }
                    _ => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            out.push(json!({ "type": "input_text", "text": t }));
                        }
                    }
                }
            }
            if out.is_empty() {
                out.push(json!({ "type": "input_text", "text": "" }));
            }
            out
        }
        _ => vec![json!({ "type": "input_text", "text": flatten_text_content(content) })],
    }
}

pub(crate) fn chat_req_to_responses(body: &[u8]) -> Result<ChatBridgeRequest, String> {
    let req: Value = serde_json::from_slice(body)
        .map_err(|e| format!("invalid Chat Completions JSON request: {e}"))?;
    let Some(obj) = req.as_object() else {
        return Err("Chat Completions request must be a JSON object".into());
    };
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let mut instructions_parts: Vec<String> = Vec::new();
    let mut input_items: Vec<Value> = Vec::new();

    if let Some(messages) = obj.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let content = msg.get("content").unwrap_or(&Value::Null);
            match role {
                "system" | "developer" => {
                    let txt = flatten_text_content(content);
                    if !txt.trim().is_empty() {
                        instructions_parts.push(txt);
                    }
                }
                "user" => {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": convert_user_content(content),
                    }));
                }
                "assistant" => {
                    let txt = flatten_text_content(content);
                    if !txt.is_empty() {
                        input_items.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": txt }],
                        }));
                    }
                    if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                        for tc in tool_calls {
                            let call_id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("call_0");
                            let func = tc.get("function").unwrap_or(&Value::Null);
                            let name = func.get("name").and_then(Value::as_str).unwrap_or("");
                            let arguments = match func.get("arguments") {
                                Some(Value::String(s)) => s.clone(),
                                Some(v) if !v.is_null() => v.to_string(),
                                _ => "{}".to_string(),
                            };
                            if !name.is_empty() {
                                input_items.push(json!({
                                    "type": "function_call",
                                    "call_id": call_id,
                                    "name": name,
                                    "arguments": arguments,
                                }));
                            }
                        }
                    }
                }
                "tool" => {
                    let call_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    input_items.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": flatten_text_content(content),
                    }));
                }
                _ => {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": convert_user_content(content),
                    }));
                }
            }
        }
    }

    let mut out = Map::new();
    if !model.is_empty() {
        out.insert("model".into(), json!(model));
    }
    out.insert("input".into(), Value::Array(input_items));
    out.insert("stream".into(), json!(stream));
    out.insert("store".into(), json!(false));

    if !instructions_parts.is_empty() {
        out.insert("instructions".into(), json!(instructions_parts.join("\n\n")));
    }
    if let Some(max_tok) = obj
        .get("max_completion_tokens")
        .or_else(|| obj.get("max_tokens"))
        .and_then(Value::as_u64)
    {
        // Responses API requires max_output_tokens >= 16 on standard endpoints.
        out.insert("max_output_tokens".into(), json!(max_tok.max(16)));
    }
    if let Some(temp) = obj.get("temperature").filter(|v| v.is_number()) {
        out.insert("temperature".into(), temp.clone());
    }
    if let Some(top_p) = obj.get("top_p").filter(|v| v.is_number()) {
        out.insert("top_p".into(), top_p.clone());
    }
    if let Some(parallel) = obj.get("parallel_tool_calls").and_then(Value::as_bool) {
        out.insert("parallel_tool_calls".into(), json!(parallel));
    }
    if let Some(effort) = obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| obj.get("reasoning").and_then(|r| r.get("effort")).and_then(Value::as_str))
        && !effort.is_empty()
    {
        out.insert("reasoning".into(), json!({ "effort": effort }));
    }
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        let mut mapped = Vec::new();
        for t in tools {
            let kind = t.get("type").and_then(Value::as_str).unwrap_or("function");
            if kind == "function"
                && let Some(f) = t.get("function").and_then(Value::as_object)
            {
                let mut item = Map::new();
                item.insert("type".into(), json!("function"));
                if let Some(name) = f.get("name") {
                    item.insert("name".into(), name.clone());
                }
                if let Some(desc) = f.get("description") {
                    item.insert("description".into(), desc.clone());
                }
                if let Some(params) = f.get("parameters") {
                    item.insert("parameters".into(), params.clone());
                }
                if let Some(strict) = f.get("strict") {
                    item.insert("strict".into(), strict.clone());
                }
                mapped.push(Value::Object(item));
            } else {
                mapped.push(t.clone());
            }
        }
        if !mapped.is_empty() {
            out.insert("tools".into(), Value::Array(mapped));
        }
    }
    if let Some(tc) = obj.get("tool_choice") {
        let mapped_tc = if let Some(s) = tc.as_str() {
            json!(s)
        } else if let Some(f) = tc.get("function").and_then(|v| v.get("name")).and_then(Value::as_str) {
            json!({ "type": "function", "name": f })
        } else {
            tc.clone()
        };
        out.insert("tool_choice".into(), mapped_tc);
    }

    let serialized = serde_json::to_vec(&Value::Object(out))
        .map_err(|e| format!("serialize Responses request: {e}"))?;
    Ok(ChatBridgeRequest {
        body: serialized,
        model,
        stream,
    })
}

fn map_usage(usage: &Value) -> Option<Value> {
    let obj = usage.as_object()?;
    let input = obj.get("input_tokens").and_then(Value::as_u64)?;
    let output = obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let total = obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| input.saturating_add(output));
    let mut out = Map::new();
    out.insert("prompt_tokens".into(), json!(input));
    out.insert("completion_tokens".into(), json!(output));
    out.insert("total_tokens".into(), json!(total));
    if let Some(cached) = obj
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
    {
        out.insert(
            "prompt_tokens_details".into(),
            json!({ "cached_tokens": cached }),
        );
    }
    Some(Value::Object(out))
}

async fn write_parts<W: AsyncWrite + Unpin>(sock: &mut W, parts: &[&[u8]]) -> Result<(), String> {
    tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
        for p in parts {
            sock.write_all(p).await?;
        }
        sock.flush().await
    })
    .await
    .map_err(|_| "write Chat Completions reply timed out".to_string())?
    .map_err(|e| format!("write Chat Completions reply: {e}"))
}

async fn write_chunk<W: AsyncWrite + Unpin>(sock: &mut W, payload: &[u8]) -> Result<(), String> {
    if payload.is_empty() {
        return Ok(());
    }
    let head = format!("{:x}\r\n", payload.len());
    write_parts(sock, &[head.as_bytes(), payload, b"\r\n"]).await
}

fn build_sse_chunk(
    id: &str,
    created: u64,
    model: &str,
    delta: Value,
    finish_reason: Option<&str>,
    usage: Option<Value>,
) -> Vec<u8> {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(id));
    obj.insert("object".into(), json!("chat.completion.chunk"));
    obj.insert("created".into(), json!(created));
    obj.insert("model".into(), json!(model));
    obj.insert(
        "choices".into(),
        json!([{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }]),
    );
    if let Some(u) = usage {
        obj.insert("usage".into(), u);
    }
    let mut line = format!("data: {}\n\n", Value::Object(obj));
    line.shrink_to_fit();
    line.into_bytes()
}

pub(crate) fn responses_json_to_chat(resp_val: &Value, model_hint: &str) -> Value {
    let id = resp_val
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("chatcmpl-omt");
    let created = resp_val
        .get("created_at")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let model = resp_val
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_hint);

    let mut content_parts: Vec<String> = Vec::new();
    let mut reasoning_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    if let Some(outputs) = resp_val.get("output").and_then(Value::as_array) {
        for item in outputs {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "message" => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for p in parts {
                            if let Some(t) = p.get("text").and_then(Value::as_str) {
                                content_parts.push(t.to_string());
                            }
                        }
                    }
                }
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
                        for s in summary {
                            if let Some(t) = s.get("text").and_then(Value::as_str) {
                                reasoning_parts.push(t.to_string());
                            }
                        }
                    }
                }
                "function_call" => {
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let arguments = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}");
                    tool_calls.push(json!({
                        "id": call_id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": arguments,
                        }
                    }));
                }
                _ => {}
            }
        }
    }
    if content_parts.is_empty()
        && let Some(text) = resp_val.get("output_text").and_then(Value::as_str)
        && !text.is_empty()
    {
        content_parts.push(text.to_string());
    }

    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    if content_parts.is_empty() && !tool_calls.is_empty() {
        msg.insert("content".into(), Value::Null);
    } else {
        msg.insert("content".into(), json!(content_parts.join("")));
    }
    if !reasoning_parts.is_empty() {
        msg.insert("reasoning_content".into(), json!(reasoning_parts.join("")));
    }
    if !tool_calls.is_empty() {
        msg.insert("tool_calls".into(), Value::Array(tool_calls.clone()));
    }

    let status = resp_val
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls"
    } else if status == "incomplete" {
        "length"
    } else {
        "stop"
    };

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("object".into(), json!("chat.completion"));
    out.insert("created".into(), json!(created));
    out.insert("model".into(), json!(model));
    out.insert(
        "choices".into(),
        json!([{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": finish_reason,
        }]),
    );
    if let Some(u) = resp_val.get("usage").and_then(map_usage) {
        out.insert("usage".into(), u);
    }
    Value::Object(out)
}

pub(crate) async fn stream_responses_to_chat<W: AsyncWrite + Unpin>(
    mut resp: reqwest::Response,
    req: &ChatBridgeRequest,
    sock: &mut W,
) -> Result<(), String> {
    let is_sse = req.stream
        || resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if !is_sse {
        let mut raw = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("read Responses reply: {}", e.without_url()))?
        {
            if raw.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err("Responses reply exceeds size limit".into());
            }
            raw.extend_from_slice(&chunk);
        }
        let val: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("parse Responses JSON reply: {e}"))?;
        let body = responses_json_to_chat(&val, &req.model).to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        return write_parts(sock, &[head.as_bytes(), body.as_bytes()]).await;
    }

    let head = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/event-stream; charset=utf-8\r\n",
        "Cache-Control: no-cache\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Connection: close\r\n\r\n"
    );
    write_parts(sock, &[head.as_bytes()]).await?;

    let mut decoder = SseDecoder::for_gemini_bridge();
    let mut resp_id = "chatcmpl-omt".to_string();
    let mut created: u64 = 0;
    let mut model = req.model.clone();
    let mut sent_role = false;
    let mut saw_tool_calls = false;
    let mut finished = false;
    let mut tool_idx_by_item: HashMap<String, usize> = HashMap::new();
    let mut next_tool_idx: usize = 0;

    let mut handle_event = |ev: Value| -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        if ev.as_str() == Some("[DONE]") {
            if !finished {
                finished = true;
                chunks.push(build_sse_chunk(
                    &resp_id,
                    created,
                    &model,
                    json!({}),
                    Some(if saw_tool_calls { "tool_calls" } else { "stop" }),
                    None,
                ));
            }
            return chunks;
        }
        let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "response.created" | "response.in_progress" => {
                if let Some(r) = ev.get("response") {
                    if let Some(id) = r.get("id").and_then(Value::as_str) {
                        resp_id = id.to_string();
                    }
                    if let Some(c) = r.get("created_at").and_then(Value::as_u64) {
                        created = c;
                    }
                    if let Some(m) = r.get("model").and_then(Value::as_str)
                        && !m.is_empty()
                    {
                        model = m.to_string();
                    }
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = ev.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let mut d = Map::new();
                    if !sent_role {
                        d.insert("role".into(), json!("assistant"));
                        sent_role = true;
                    }
                    d.insert("content".into(), json!(delta));
                    chunks.push(build_sse_chunk(
                        &resp_id,
                        created,
                        &model,
                        Value::Object(d),
                        None,
                        None,
                    ));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = ev.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let mut d = Map::new();
                    if !sent_role {
                        d.insert("role".into(), json!("assistant"));
                        sent_role = true;
                    }
                    d.insert("reasoning_content".into(), json!(delta));
                    chunks.push(build_sse_chunk(
                        &resp_id,
                        created,
                        &model,
                        Value::Object(d),
                        None,
                        None,
                    ));
                }
            }
            "response.output_item.added" => {
                if let Some(item) = ev.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    saw_tool_calls = true;
                    let item_id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_0");
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let idx = next_tool_idx;
                    next_tool_idx += 1;
                    if !item_id.is_empty() {
                        tool_idx_by_item.insert(item_id, idx);
                    }
                    let mut d = Map::new();
                    if !sent_role {
                        d.insert("role".into(), json!("assistant"));
                        sent_role = true;
                    }
                    d.insert(
                        "tool_calls".into(),
                        json!([{
                            "index": idx,
                            "id": call_id,
                            "type": "function",
                            "function": { "name": name, "arguments": "" }
                        }]),
                    );
                    chunks.push(build_sse_chunk(
                        &resp_id,
                        created,
                        &model,
                        Value::Object(d),
                        None,
                        None,
                    ));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = ev.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let item_id = ev.get("item_id").and_then(Value::as_str).unwrap_or("");
                    let idx = tool_idx_by_item
                        .get(item_id)
                        .copied()
                        .unwrap_or_else(|| next_tool_idx.saturating_sub(1));
                    chunks.push(build_sse_chunk(
                        &resp_id,
                        created,
                        &model,
                        json!({
                            "tool_calls": [{
                                "index": idx,
                                "function": { "arguments": delta }
                            }]
                        }),
                        None,
                        None,
                    ));
                }
            }
            "response.completed" | "response.incomplete" => {
                let r = ev.get("response").unwrap_or(&Value::Null);
                let usage = r.get("usage").and_then(map_usage);
                let reason = if saw_tool_calls {
                    "tool_calls"
                } else if kind == "response.incomplete" {
                    "length"
                } else {
                    "stop"
                };
                finished = true;
                chunks.push(build_sse_chunk(
                    &resp_id,
                    created,
                    &model,
                    json!({}),
                    Some(reason),
                    usage,
                ));
            }
            _ => {}
        }
        chunks
    };

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read Responses SSE chunk: {}", e.without_url()))?
    {
        for slice in chunk.split_inclusive(|b| *b == b'\n' || *b == b'\r') {
            if let Some(ev) = decoder.push(slice)? {
                for out in handle_event(ev) {
                    write_chunk(sock, &out).await?;
                }
            }
        }
    }
    if let Some(ev) = decoder.push(b"\n")? {
        for out in handle_event(ev) {
            write_chunk(sock, &out).await?;
        }
    }
    if !finished {
        let final_chunk = build_sse_chunk(
            &resp_id,
            created,
            &model,
            json!({}),
            Some(if saw_tool_calls { "tool_calls" } else { "stop" }),
            None,
        );
        write_chunk(sock, &final_chunk).await?;
    }
    write_chunk(sock, b"data: [DONE]\n\n").await?;
    write_parts(sock, &[b"0\r\n\r\n"]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_chat_completions_request_with_tools_and_vision_to_responses() {
        let raw = serde_json::to_vec(&json!({
            "model": "gpt-6.3-astra",
            "stream": true,
            "max_tokens": 1,
            "reasoning_effort": "medium",
            "messages": [
                { "role": "system", "content": "Be concise." },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": "describe this" },
                        { "type": "image_url", "image_url": { "url": "data:image/png;base64,AA==" } }
                    ]
                },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{\"path\":\"a.txt\"}" }
                    }]
                },
                { "role": "tool", "tool_call_id": "call_1", "content": "hello" }
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": { "type": "object" }
                }
            }],
            "tool_choice": { "type": "function", "function": { "name": "read_file" } }
        }))
        .unwrap();

        let translated = chat_req_to_responses(&raw).unwrap();
        assert_eq!(translated.model, "gpt-6.3-astra");
        assert!(translated.stream);
        let v: Value = serde_json::from_slice(&translated.body).unwrap();
        assert_eq!(v["instructions"], "Be concise.");
        assert_eq!(v["store"], false);
        assert_eq!(v["max_output_tokens"], 16);
        assert_eq!(v["reasoning"]["effort"], "medium");
        assert_eq!(v["tools"][0]["type"], "function");
        assert_eq!(v["tools"][0]["name"], "read_file");
        assert_eq!(v["tool_choice"], json!({ "type": "function", "name": "read_file" }));
        assert_eq!(v["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(v["input"][1]["type"], "function_call");
        assert_eq!(v["input"][1]["call_id"], "call_1");
        assert_eq!(v["input"][2]["type"], "function_call_output");
        assert_eq!(v["input"][2]["output"], "hello");
    }

    #[test]
    fn converts_non_streaming_responses_json_to_chat_completion() {
        let resp = json!({
            "id": "resp_123",
            "created_at": 1700000000,
            "model": "gpt-6.3-astra",
            "status": "completed",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "OK" }]
                }
            ],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 2,
                "total_tokens": 12,
                "input_tokens_details": { "cached_tokens": 4 }
            }
        });
        let chat = responses_json_to_chat(&resp, "fallback");
        assert_eq!(chat["object"], "chat.completion");
        assert_eq!(chat["choices"][0]["message"]["content"], "OK");
        assert_eq!(chat["choices"][0]["finish_reason"], "stop");
        assert_eq!(chat["usage"]["prompt_tokens"], 10);
        assert_eq!(chat["usage"]["completion_tokens"], 2);
        assert_eq!(chat["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
    }

    #[test]
    fn detects_responses_only_rejection_from_pirten_style_gateway() {
        let body = r#"{"error":{"code":"invalid_request_error","message":"本站当前仅开放 OpenAI Responses 协议（/v1/responses），请在客户端切换到 Responses 接口模式"}}"#.as_bytes();
        assert!(should_fallback_to_responses(
            reqwest::StatusCode::BAD_REQUEST,
            body
        ));
        assert!(should_fallback_to_responses(
            reqwest::StatusCode::NOT_FOUND,
            b""
        ));
        assert!(!should_fallback_to_responses(
            reqwest::StatusCode::BAD_REQUEST,
            br#"{"error":{"message":"invalid api key"}}"#
        ));
    }
}
