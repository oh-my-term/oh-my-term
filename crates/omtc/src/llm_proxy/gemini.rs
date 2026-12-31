//! Gemini Developer API adapter for agy. Its ACP catalog only names native
//! models, while the session lease selects the upstream model for every call.
mod stream;

use super::{LlmProtocol, LlmProviderConfig, with_provider_headers};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

// The slot belongs to one binding, not the session ID. A late response on
// an old connection can only update that old binding's slot.
#[derive(Clone, Default)]
pub(super) struct UsageSlot(std::sync::Arc<std::sync::Mutex<Option<Value>>>);

impl UsageSlot {
    fn record(&self, usage: &Value, anthropic: bool) {
        let (input, output, read, write) = if anthropic {
            (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
                usage["cache_read_input_tokens"].as_u64(),
                usage["cache_creation_input_tokens"].as_u64(),
            )
        } else {
            let prompt = usage["prompt_tokens"].as_u64();
            let cached = usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_cache_hit_tokens"].as_u64());
            (
                prompt.map(|n| n.saturating_sub(cached.unwrap_or(0))),
                usage["completion_tokens"].as_u64(),
                cached.zip(prompt).map(|(n, p)| n.min(p)),
                None,
            )
        };
        let prompt = input
            .unwrap_or(0)
            .saturating_add(read.unwrap_or(0))
            .saturating_add(write.unwrap_or(0));
        let used = prompt.saturating_add(output.unwrap_or(0));
        let event = (input.is_some() && output.is_some() && prompt > 0).then(|| json!({
            "type":"usage_update", "usage_source":"provider", "used":used, "total_tokens":used,
            "input_tokens":input, "output_tokens":output, "cached_read_tokens":read.unwrap_or(0),
            "cached_write_tokens":write.unwrap_or(0)
        }));
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = event;
    }

    pub(super) fn snapshot(&self) -> Value {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| json!({"type":"usage_update","usage_source":"unavailable"}))
    }
}

fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(v: &Value) -> String {
    array(v, "parts")
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn translate_request(input: &Value, provider: &LlmProviderConfig) -> Result<Value, &'static str> {
    let model = provider
        .default_model
        .as_deref()
        .ok_or("Missing upstream model")?;
    let anthropic = provider.protocol == LlmProtocol::Anthropic;
    let mut messages = Vec::new();
    let system = text(&input["systemInstruction"]);
    if !anthropic && !system.is_empty() {
        messages.push(json!({"role":"system","content":system}));
    }
    let mut pending = Vec::<(String, String)>::new();
    let mut serial = 0;
    for turn in array(input, "contents") {
        let role = if turn["role"] == "model" {
            "assistant"
        } else {
            "user"
        };
        let mut parts = Vec::new();
        let mut results = Vec::new();
        let mut calls = Vec::new();
        let mut reasoning = String::new();
        for part in array(turn, "parts") {
            if let Some(t) = part["text"].as_str() {
                if part["thought"] == true {
                    reasoning.push_str(t);
                } else if !t.is_empty() {
                    parts.push(json!({"type":"text","text":t}));
                }
            } else if let Some(call) = part.get("functionCall") {
                serial += 1;
                let name = call["name"].as_str().ok_or("Invalid tool name")?;
                let id = call["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{serial}"));
                let args = call.get("args").cloned().unwrap_or(json!({}));
                pending.push((name.into(), id.clone()));
                if anthropic {
                    parts.push(json!({"type":"tool_use","name":name,"id":id,"input":args}));
                } else {
                    calls.push(json!({"type":"function","id":id,"function":{"name":name,"arguments":args.to_string()}}));
                }
            } else if let Some(res) = part.get("functionResponse") {
                let index = pending
                    .iter()
                    .position(|(_, id)| res["id"] == *id)
                    .or_else(|| pending.iter().position(|(name, _)| res["name"] == *name))
                    .ok_or("Missing matching tool call")?;
                let (_, id) = pending.remove(index);
                let result = res["response"].to_string();
                if anthropic {
                    results.push(json!({"type":"tool_result","tool_use_id":id,"content":result}));
                } else {
                    messages.push(json!({"role":"tool","tool_call_id":id,"content":result}));
                }
            } else if let Some(data) = part.get("inlineData") {
                let mime = data["mimeType"]
                    .as_str()
                    .filter(|m| m.starts_with("image/"))
                    .ok_or("Unsupported inline media")?;
                let b64 = data["data"].as_str().ok_or("Missing image data")?;
                parts.push(if anthropic {
                    json!({"type":"image","source":{"type":"base64","media_type":mime,"data":b64}})
                } else {
                    json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{b64}")}})
                });
            } else {
                return Err("Unsupported Gemini content part");
            }
        }
        // agy can replay functionResponse turns with role=model. Anthropic
        // requires results first in a user message, even in restored history.
        if !results.is_empty() {
            if role == "user" {
                results.append(&mut parts);
            }
            messages.push(json!({"role":"user","content":results}));
        }
        if parts.is_empty() && calls.is_empty() {
            continue;
        }
        let content = if !anthropic && parts.iter().all(|p| p["type"] == "text") {
            Value::String(parts.iter().filter_map(|p| p["text"].as_str()).collect())
        } else {
            Value::Array(parts)
        };
        let mut message = json!({"role":role,"content":content});
        if !calls.is_empty() {
            message["tool_calls"] = json!(calls);
        }
        if !anthropic && role == "assistant" && !reasoning.is_empty() {
            message["reasoning_content"] = json!(reasoning);
        }
        messages.push(message);
    }
    let mut tools = Vec::new();
    for group in array(input, "tools") {
        for tool in array(group, "functionDeclarations") {
            let schema = tool
                .get("parametersJsonSchema")
                .or_else(|| tool.get("parameters"))
                .cloned()
                .unwrap_or(json!({"type":"object","properties":{}}));
            let mut def = json!({"name":tool["name"],"description":tool["description"].as_str().unwrap_or("")});
            if anthropic {
                def["input_schema"] = schema;
                tools.push(def);
            } else {
                def["parameters"] = schema;
                tools.push(json!({"type":"function","function":def}));
            }
        }
    }
    let mut out = json!({"model":model,"messages":messages,"stream":false});
    if !tools.is_empty() {
        out["tools"] = json!(tools);
    }
    let config = &input["generationConfig"];
    let limit = provider.find_model(model).and_then(|m| m.max_output_tokens);
    if anthropic || limit.is_some() {
        let cap = limit.unwrap_or(8192);
        out["max_tokens"] = json!(config["maxOutputTokens"].as_u64().unwrap_or(cap).min(cap));
    }
    if anthropic && !system.is_empty() {
        out["system"] = json!(system);
    }
    if let Some(t) = config["temperature"].as_f64() {
        out["temperature"] = json!(t.min(if anthropic { 1.0 } else { 2.0 }));
    }
    if config.get("responseMimeType").and_then(Value::as_str) == Some("application/json")
        && !anthropic
    {
        out["response_format"] = json!({"type":"json_object"});
    }
    Ok(out)
}

// Anthropic reports cache hits and writes separately. Gemini expects the
// whole prompt, including cached tokens, when deciding when to compact.
fn anthropic_prompt_tokens(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .filter_map(|key| usage[*key].as_u64())
    .fold(0, u64::saturating_add)
}

fn translate_reply(response: &Value, protocol: LlmProtocol) -> Result<Value, &'static str> {
    let mut parts = Vec::new();
    let usage = &response["usage"];
    let (input, output, stop) = if protocol == LlmProtocol::Anthropic {
        for item in array(response, "content") {
            match item["type"].as_str() {
                Some("text") => parts.push(json!({"text":item["text"]})),
                Some("thinking") => parts.push(json!({"text":item["thinking"],"thought":true})),
                Some("tool_use") => parts.push(json!({"functionCall":{"name":item["name"],"args":item["input"],"id":item["id"]}})),
                _ => {}
            }
        }
        (
            Some(anthropic_prompt_tokens(usage)),
            usage["output_tokens"].as_u64(),
            response["stop_reason"] == "max_tokens",
        )
    } else {
        let choice = &response["choices"][0];
        let message = &choice["message"];
        if let Some(t) = message["reasoning_content"].as_str() {
            parts.push(json!({"thought":true,"text":t}));
        }
        if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
            parts.push(json!({"text":t}));
        }
        for call in array(message, "tool_calls") {
            let f = &call["function"];
            let args: Value =
                serde_json::from_str(f["arguments"].as_str().ok_or("Missing tool arguments")?)
                    .map_err(|_| "Invalid tool arguments")?;
            parts.push(json!({"functionCall":{"id":call["id"],"name":f["name"],"args":args}}));
        }
        (
            usage["prompt_tokens"].as_u64(),
            usage["completion_tokens"].as_u64(),
            choice["finish_reason"] == "length",
        )
    };
    if parts.is_empty() {
        return Err("Upstream returned no text or tools");
    }
    let (input, output) = (input.unwrap_or(0), output.unwrap_or(0));
    Ok(
        json!({"candidates":[{"content":{"role":"model","parts":parts},"finishReason":if stop {"MAX_TOKENS"} else {"STOP"}}],
    "usageMetadata":{"promptTokenCount":input,"candidatesTokenCount":output,"totalTokenCount":input.saturating_add(output)}}),
    )
}

// Never echo upstream messages: they can quote the prompt or credentials.
fn context_counts(message: &str) -> Option<(u32, u32, u32)> {
    let (_, rest) = message.split_once("prompt (")?;
    let (input, rest) = rest.split_once(" tokens) + max tokens (")?;
    let (output, rest) = rest.split_once(") exceeds the context (")?;
    let (limit, _) = rest.split_once(')')?;
    Some((
        input.parse().ok()?,
        output.parse().ok()?,
        limit.parse().ok()?,
    ))
}

fn rejection_reason(value: &Value) -> String {
    let fields = [
        "/error/message",
        "/message",
        "/error",
        "/error/code",
        "/error/type",
        "/error/param",
        "/error/details/message",
        "/error/details/0/message",
        "/error/details/0/reason",
        "/error/details/0/fieldViolations/0/description",
        "/error/error/message",
        "/error/metadata/raw",
        "/detail",
        "/detail/0/msg",
    ];
    for field in fields {
        if let Some((input, output, limit)) = value
            .pointer(field)
            .and_then(Value::as_str)
            .and_then(context_counts)
        {
            let advice = if input >= limit {
                "Input alone fills the window. Shorten the history or use a larger context window."
            } else {
                "Reduce the output budget or shorten the history."
            };
            return format!(
                "Context window exceeded: input {input} + output budget {output} > limit {limit} tokens. {advice}"
            );
        }
    }
    for field in fields {
        let Some(detail) = value.pointer(field).and_then(Value::as_str) else {
            continue;
        };
        let detail = detail.to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|term| detail.contains(term));
        if has(&[
            "context_length_exceeded",
            "maximum context",
            "exceeds the context",
            "context window exceeded",
            "prompt is too long",
            "too many input tokens",
        ]) {
            return "Context window exceeded: shorten the history or use a larger context window"
                .into();
        }
        if has(&[
            "content_filter",
            "content policy",
            "sensitive content",
            "content management policy",
        ]) {
            return "Provider reported a content policy rejection".into();
        }
        if has(&["reasoning_content", "thinking block"]) {
            return "Provider rejected reasoning history".into();
        }
        if has(&["unsupported model", "model_not_found", "model not found"]) {
            return "Selected model is unavailable on this provider".into();
        }
        if has(&["max_tokens", "max_output_tokens"]) {
            return "Provider rejected Gemini bridge request: token limit parameter".into();
        }
        if has(&["tool_result", "tool_use", "tool_call"]) {
            return "Provider rejected Gemini bridge request: tool history".into();
        }
        if has(&["image", "multimodal", "media_type"]) {
            return "Provider rejected Gemini bridge request: media input".into();
        }
        if has(&["payload too large", "request body too large"]) {
            return "Provider rejected Gemini bridge request: request body too large".into();
        }
    }
    match value["error"]["code"]
        .as_str()
        .or(value["error"]["type"].as_str())
    {
        Some("upstream_error") => match value["error"]["message"].as_str() {
            Some("The request could not be completed.") =>
                "Provider returned upstream_error: The request could not be completed. Check provider logs for the rejected input.",
            None | Some("") =>
                "Provider returned upstream_error without a diagnostic message. Check provider logs at the indicated time.",
            _ => "Provider returned upstream_error with an unclassified message. Check provider logs at the indicated time.",
        }
        Some("invalid_request_error") => {
            "Provider returned invalid_request_error without a recognized parameter"
        }
        Some("insufficient_quota") => "Provider quota exhausted",
        Some("rate_limit_exceeded" | "rate_limit_error") => "Provider rate limit exceeded",
        Some("authentication_error" | "invalid_api_key") => "Provider authentication failed",
        _ => "Provider returned an unclassified error. Check provider logs at the indicated time.",
    }
    .into()
}

// Return only trace IDs in known formats. Never forward arbitrary headers or error bodies.
fn rejection_detail(value: &Value, headers: &reqwest::header::HeaderMap) -> String {
    with_request_id(rejection_reason(value), value, headers)
}

fn with_request_id(
    mut reason: String,
    value: &Value,
    headers: &reqwest::header::HeaderMap,
) -> String {
    let id = ["x-request-id", "request-id", "x-trace-id"]
        .iter()
        .filter_map(|key| headers.get(*key)?.to_str().ok())
        .chain(value["request_id"].as_str())
        .chain(value["error"]["request_id"].as_str())
        .find(|id| {
            let raw = id.strip_prefix("req_").unwrap_or(id);
            (matches!(raw.len(), 16 | 24 | 32) && raw.bytes().all(|b| b.is_ascii_hexdigit()))
                || (raw.len() == 36
                    && raw.bytes().enumerate().all(|(i, b)| {
                        if matches!(i, 8 | 13 | 18 | 23) {
                            b == b'-'
                        } else {
                            b.is_ascii_hexdigit()
                        }
                    }))
        });
    if let Some(id) = id {
        reason.push_str(&format!(" (request ID {id})"));
    }
    reason
}

fn upstream_status(value: &Value) -> u16 {
    let code = &value["error"]["code"];
    code.as_u64()
        .or_else(|| code.as_str()?.parse().ok())
        .filter(|n| (400..600).contains(n))
        .unwrap_or(502) as u16
}

fn gemini_error(code: u16, stage: &str, reason: &str) -> Value {
    let status = match code {
        400 | 422 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        413 | 429 => "RESOURCE_EXHAUSTED",
        408 => "DEADLINE_EXCEEDED",
        500 => "INTERNAL",
        502 | 503 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        _ => "UNKNOWN",
    };
    json!({"error":{"code":code,"status":status,"message":reason,"details":[{
        "@type":"type.googleapis.com/google.rpc.ErrorInfo",
        "domain":"omtc.gemini","reason":stage,
        "metadata":{"description":reason,"status":code.to_string(),
            "timestamp_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().to_string()}
    }]}})
}

pub(super) async fn fail(
    sock: &mut TcpStream,
    code: u16,
    stage: &str,
    reason: &str,
) -> Result<(), String> {
    write_failure(sock, code, gemini_error(code, stage, reason)).await
}

// Preserve the known gateway envelope without forwarding arbitrary provider text.
// A generic rejection is not evidence of a context limit or a policy decision.
fn provider_error(
    code: u16,
    stage: &str,
    value: &Value,
    headers: &reqwest::header::HeaderMap,
) -> Value {
    let mut error = gemini_error(code, stage, &rejection_detail(value, headers));
    let metadata = &mut error["error"]["details"][0]["metadata"];
    if value["error"]["type"] == "invalid_request_error" {
        metadata["upstream_type"] = json!("invalid_request_error");
    }
    if value["error"]["code"] == "upstream_error" {
        metadata["upstream_code"] = json!("upstream_error");
    }
    error
}

async fn write_failure(sock: &mut TcpStream, code: u16, error: Value) -> Result<(), String> {
    let payload = error.to_string();
    sock.write_all(format!(
        "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    ).as_bytes()).await.map_err(|e| e.to_string())
}

async fn upstream_rejection(resp: &mut reqwest::Response, request: &Value) -> Value {
    let mut detail = Vec::new();
    let read = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| "Interrupted provider error body")?
        {
            if detail.len() + chunk.len() > 65536 {
                return Err("Provider error body exceeds 64 KiB");
            }
            detail.extend_from_slice(&chunk);
        }
        if detail.is_empty() {
            return Err("Provider returned an empty error body");
        }
        serde_json::from_slice::<Value>(&detail)
            .map_err(|_| "Provider error body is not valid JSON")
    })
    .await
    .unwrap_or(Err("Timed out reading provider error body"));
    let status = resp.status().as_u16();
    let mut error = match read {
        Ok(value) => provider_error(status, "UPSTREAM_HTTP", &value, resp.headers()),
        Err(reason) => gemini_error(
            status,
            "UPSTREAM_HTTP",
            &with_request_id(reason.into(), &Value::Null, resp.headers()),
        ),
    };
    // Report positions and sizes only. The last result need not be the cause.
    let metadata = &mut error["error"]["details"][0]["metadata"];
    let messages = array(request, "messages");
    metadata["message_count"] = json!(messages.len().to_string());
    for (index, message) in messages.iter().enumerate().rev() {
        let result = if message["role"] == "tool" {
            message["content"].as_str()
        } else {
            array(message, "content")
                .iter()
                .rev()
                .find(|part| part["type"] == "tool_result")
                .and_then(|part| part["content"].as_str())
        };
        if let Some(content) = result {
            metadata["last_tool_result_message_index"] = json!(index.to_string());
            metadata["last_tool_result_bytes"] = json!(content.len().to_string());
            break;
        }
    }
    error
}

pub(super) async fn serve(
    sock: &mut TcpStream,
    client: &reqwest::Client,
    provider: &LlmProviderConfig,
    sid: &str,
    (method, target): (&reqwest::Method, &str),
    body: &[u8],
    usage: UsageSlot,
) -> Result<(), String> {
    let path = target.split('?').next().unwrap_or("");
    let stream = path.ends_with(":streamGenerateContent");
    if method != reqwest::Method::POST
        || !path.starts_with("/v1beta/models/")
        || !(stream || path.ends_with(":generateContent"))
    {
        return fail(
            sock,
            400,
            "UNSUPPORTED_OPERATION",
            "Unsupported Gemini operation",
        )
        .await;
    }
    let input = serde_json::from_slice(body)
        .map_err(|_| "Invalid Gemini request")
        .and_then(|v| translate_request(&v, provider));
    let mut request = match input {
        Ok(v) => v,
        Err(e) => {
            return fail(sock, 400, "REQUEST_TRANSLATION", e).await;
        }
    };
    let base = provider.base_url.trim_end_matches('/');
    let version = if base.ends_with("/v1") { "" } else { "/v1" };
    let anthropic = provider.protocol == LlmProtocol::Anthropic;
    if stream {
        request["stream"] = json!(true);
        if !anthropic {
            request["stream_options"] = json!({"include_usage":true});
        }
    }
    let endpoint = if anthropic {
        "messages"
    } else {
        "chat/completions"
    };
    let mut req = client
        .post(format!("{base}{version}/{endpoint}"))
        .json(&request);
    if anthropic && !provider.custom_headers.contains_key("anthropic-version") {
        req = req.header("anthropic-version", "2023-06-01");
    }
    if !provider.custom_headers.contains_key("x-opencode-session")
        && super::is_opencode_ai_base_url(base)
        && let Some(sid) = super::opencode_session_header_value(sid)
    {
        req = req.header("x-opencode-session", sid);
    }
    let mut resp = match with_provider_headers(req, provider).send().await {
        Ok(r) => r,
        Err(e) => {
            let (code, reason) = if e.is_timeout() {
                (504, "Provider timed out before sending response headers")
            } else if e.is_connect() {
                (
                    502,
                    "Connection to provider failed before receiving headers",
                )
            } else if e.is_builder() {
                (502, "Invalid provider URL or request header")
            } else {
                (502, "Provider request failed before receiving headers")
            };
            return fail(sock, code, "UPSTREAM_TRANSPORT", reason).await;
        }
    };
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let error = upstream_rejection(&mut resp, &request).await;
        return write_failure(sock, status, error).await;
    }
    if stream
        && resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"))
    {
        return stream::relay(sock, resp, &provider.protocol, usage).await;
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return fail(sock, 502, "UPSTREAM_READ", "Provider response interrupted").await;
            }
        };
        if bytes.len() + chunk.len() > super::MAX_REQ_BODY_BYTES {
            return fail(sock, 502, "UPSTREAM_SIZE", "Provider response too large").await;
        }
        bytes.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice::<Value>(&bytes);
    if let Ok(v) = &value
        && !v["error"].is_null()
    {
        let code = upstream_status(v);
        return write_failure(
            sock,
            code,
            provider_error(code, "UPSTREAM_JSON", v, resp.headers()),
        )
        .await;
    }
    let translated = value
        .map_err(|_| "Invalid provider JSON response")
        .and_then(|v| {
            let reply = translate_reply(&v, provider.protocol.clone())?;
            usage.record(&v["usage"], provider.protocol == LlmProtocol::Anthropic);
            Ok(reply)
        });
    let reply = match translated {
        Ok(v) => v,
        Err(e) => {
            return fail(sock, 502, "RESPONSE_TRANSLATION", e).await;
        }
    };
    let (content_type, payload) = if stream {
        ("text/event-stream", format!("data: {reply}\n\n"))
    } else {
        ("application/json", reply.to_string())
    };
    sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",payload.len()).as_bytes()).await.map_err(|e|e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(protocol: &str) -> LlmProviderConfig {
        serde_json::from_value(json!({
            "id":"custom","name":"Custom","protocol":protocol,
            "base_url":"http://localhost:4000","api_key":"test-only","default_model":"test-model"
        }))
        .unwrap()
    }

    #[test]
    fn gemini_usage_counts_cache_once_and_keeps_bindings_separate() {
        let old = UsageSlot::default();
        let active = UsageSlot::default();
        active.record(
            &json!({"prompt_tokens":30000,"prompt_tokens_details":{"cached_tokens":18000},
            "completion_tokens":2000}),
            false,
        );
        old.record(
            &json!({"input_tokens":5,"cache_creation_input_tokens":7,
            "cache_read_input_tokens":11,"output_tokens":3}),
            true,
        );
        assert_eq!(active.snapshot()["used"], 32000);
        assert_eq!(active.snapshot()["input_tokens"], 12000);
        assert_eq!(active.snapshot()["cached_read_tokens"], 18000);
        assert_eq!(old.snapshot()["used"], 26);
        active.record(&json!({"prompt_tokens":0,"completion_tokens":2700}), false);
        assert_eq!(active.snapshot()["usage_source"], "unavailable");
        active.record(&Value::Null, false);
        assert!(active.snapshot()["used"].is_null());
    }

    #[test]
    fn gemini_tools_round_trip_with_matching_ids() {
        let input = json!({
            "systemInstruction":{"parts":[{"text":"System"}]},
            "tools":[{"functionDeclarations":[{"name":"read","parametersJsonSchema":{"type":"object"}}]}],
            "contents":[
                {"role":"user","parts":[{"text":"read"}]},
                {"role":"model","parts":[{"functionCall":{"name":"read","args":{"path":"file"}}}]},
                {"role":"user","parts":[{"functionResponse":{"name":"read","response":{"result":"ok"}}}]}
            ]
        });
        let req = translate_request(&input, &provider("openai")).unwrap();
        assert_eq!(req["model"], "test-model");
        assert_eq!(req["messages"][0]["role"], "system");
        assert_eq!(req["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(req["messages"][3]["tool_call_id"], "call_1");
        assert_eq!(req["tools"][0]["function"]["parameters"]["type"], "object");
        let req = translate_request(&input, &provider("anthropic")).unwrap();
        assert_eq!(req["system"], "System");
        assert_eq!(req["messages"][1]["content"][0]["id"], "call_1");
        assert_eq!(req["messages"][2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(req["tools"][0]["input_schema"]["type"], "object");
    }

    #[tokio::test]
    async fn rejection_details_reach_gemini_over_http_and_sse() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, BufReader},
            net::TcpListener,
        };
        let error = json!({"error":{"code":400,"message":"request exceeds the context window: prompt (382300 tokens) + max tokens (8192) exceeds the context (262144); PRIVATE"}});
        let context = "382300 + output budget 8192 > limit 262144";
        for (status, mime, body, code, stage, expected) in [
            ("400 Bad Request", "application/json",
              json!({"error":{"type":"invalid_request_error","code":"upstream_error","message":"The request could not be completed."}}).to_string(),
              400, "UPSTREAM_HTTP", "The request could not be completed."),
            (
                "400 Bad Request",
                "application/json",
                error.to_string(),
                400,
                "UPSTREAM_HTTP",
                context,
            ),
            (
                "200 OK",
                "text/event-stream",
                format!("event: error\ndata: {error}\n\n"),
                400,
                "UPSTREAM_SSE",
                context,
            ),
            (
                "200 OK",
                "application/json",
                error.to_string(),
                400,
                "UPSTREAM_JSON",
                context,
            ),
            (
                "400 Bad Request",
                "application/json",
                String::new(),
                400,
                "UPSTREAM_HTTP",
                "empty error body",
            ),
            (
                "502 Bad Gateway",
                "text/html",
                "<html>PRIVATE</html>".into(),
                502,
                "UPSTREAM_HTTP",
                "not valid JSON",
            ),
            (
                "200 OK",
                "text/event-stream",
                "data: PRIVATE\n\n".into(),
                502,
                "STREAM_TRANSLATION",
                "invalid upstream SSE JSON",
            ),
            (
                "200 OK",
                "text/event-stream",
                "data: {}\n\n".into(),
                502,
                "STREAM_TRANSLATION",
                "Incomplete provider stream",
            ),
            (
                "200 OK",
                "application/json",
                "PRIVATE".into(),
                502,
                "RESPONSE_TRANSLATION",
                "Invalid provider JSON",
            ),
        ] {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut config = provider("anthropic");
            config.base_url = format!("http://{}", upstream.local_addr().unwrap());
            let fake = tokio::spawn(async move {
                let mut reader = BufReader::new(upstream.accept().await.unwrap().0);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = value.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                reader
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let mut socket = listener.accept().await.unwrap().0;
            serve(
                &mut socket,
                &reqwest::Client::builder().no_proxy().build().unwrap(),
                &config,
                "test",
                (
                    &reqwest::Method::POST,
                    "/v1beta/models/test:streamGenerateContent",
                ),
                br#"{"contents":[{"role":"user","parts":[{"text":"hello"}]},{"role":"model","parts":[{"functionCall":{"name":"read","args":{}}}]},{"role":"user","parts":[{"functionResponse":{"name":"read","response":{"result":"PRIVATE"}}}]}]}"#,
                UsageSlot::default(),
            )
            .await
            .unwrap();
            drop(socket);
            fake.await.unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).await.unwrap();
            let (_, body) = reply.split_once("\r\n\r\n").unwrap();
            let payload: Value = serde_json::from_str(body.trim_start_matches("data: ")).unwrap();
            assert_eq!(payload["error"]["code"], code);
            let info = &payload["error"]["details"][0];
            assert_eq!(info["reason"], stage);
            if stage == "UPSTREAM_HTTP" {
                let m = &info["metadata"];
                assert_eq!(m["message_count"], "3");
                assert_eq!(m["last_tool_result_message_index"], "2");
                assert_eq!(m["last_tool_result_bytes"], "20");
                if expected == "The request could not be completed." {
                    assert_eq!(m["upstream_type"], "invalid_request_error");
                    assert_eq!(m["upstream_code"], "upstream_error");
                }
            }
            assert_eq!(info["metadata"]["description"], payload["error"]["message"]);
            assert!(
                payload["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{payload}"
            );
            assert!(!reply.contains("PRIVATE"));
        }
    }

    #[test]
    fn nested_rejection_details_survive_wrapped_errors() {
        let value = json!({"error":{"code":"upstream_error","details":[{"message":"PRIVATE missing reasoning_content"}]}});
        assert_eq!(
            rejection_reason(&value),
            "Provider rejected reasoning history"
        );
    }

    #[test]
    fn upstream_diagnostics_only_expose_recognized_request_ids() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-request-id", "PRIVATE".parse().unwrap());
        let value = json!({"error":{"code":"upstream_error","message":"PRIVATE"}});
        let detail = rejection_detail(&value, &headers);
        assert!(!detail.contains("PRIVATE"));
        assert!(!detail.contains("request ID"));
        headers.insert(
            "request-id",
            "01234567-89ab-cdef-0123-456789abcdef".parse().unwrap(),
        );
        assert!(
            rejection_detail(&value, &headers)
                .contains("request ID 01234567-89ab-cdef-0123-456789abcdef")
        );
    }

    #[test]
    fn context_error_preserves_counts_not_private_details() {
        let value = json!({"error":{"code":"context_length_exceeded","message":"request exceeds the context window: prompt (382300 tokens) + max tokens (8192) exceeds the context (262144); requests are never truncated. PRIVATE max_tokens"}});
        let payload = gemini_error(400, "UPSTREAM_HTTP", &rejection_reason(&value));
        assert_eq!(payload["error"]["code"], 400);
        assert_eq!(payload["error"]["status"], "INVALID_ARGUMENT");
        assert_eq!(
            payload["error"]["message"],
            "Context window exceeded: input 382300 + output budget 8192 > limit 262144 tokens. Input alone fills the window. Shorten the history or use a larger context window."
        );
        assert_eq!(
            context_counts(
                "prompt (PRIVATE tokens) + max tokens (8192) exceeds the context (262144)"
            ),
            None
        );
        assert!(rejection_reason(&json!({"error":{"code":"upstream_error","message":"The request could not be completed."}})).contains("upstream_error"));
    }

    #[test]
    fn rejection_labels_never_echo_upstream_content() {
        for (msg, label) in [
            ("invalid tool_result id", "tool history"),
            ("context_length_exceeded", "Context window exceeded"),
            ("image not supported", "media input"),
            ("invalid max_tokens", "token limit parameter"),
        ] {
            let body = json!({"error":{"message":format!("{msg} PRIVATE")}});
            let reason = rejection_reason(&body);
            assert!(reason.contains(label));
            assert!(!reason.contains("PRIVATE"));
        }
        assert_eq!(
            rejection_reason(&json!("PRIVATE")),
            "Provider returned an unclassified error. Check provider logs at the indicated time."
        );
    }

    #[test]
    fn restored_model_tool_results_are_user_blocks_before_followup_text() {
        let input = json!({"contents":[
            {"role":"model","parts":[
                {"functionCall":{"id":"a","name":"read"}},
                {"functionCall":{"id":"b","name":"read"}}]},
            {"role":"model","parts":[
                {"functionResponse":{"id":"b","name":"read","response":{"result":"2"}}},
                {"functionResponse":{"id":"a","name":"read","response":{"result":"1"}}},
                {"text":"done"}]}
        ]});
        let req = translate_request(&input, &provider("anthropic")).unwrap();
        let messages = &req["messages"];
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"][0]["tool_use_id"], "b");
        assert_eq!(messages[1]["content"][1]["tool_use_id"], "a");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["content"][0]["text"], "done");
        let req = translate_request(&input, &provider("openai")).unwrap();
        assert_eq!(req["messages"][1]["role"], "tool");
        assert_eq!(req["messages"][2]["tool_call_id"], "a");
    }

    #[test]
    fn gemini_translates_json_replies_and_rejects_invalid_arguments() {
        let r = translate_reply(
            &json!({
                "content":[{"type":"text","text":"ok"}],
                "usage":{"input_tokens":4,"cache_read_input_tokens":400000,
                         "cache_creation_input_tokens":9600,"output_tokens":2}
            }),
            LlmProtocol::Anthropic,
        )
        .unwrap();
        assert_eq!(r["candidates"][0]["content"]["parts"][0]["text"], "ok");
        assert_eq!(r["usageMetadata"]["promptTokenCount"], 409604);
        assert_eq!(r["usageMetadata"]["totalTokenCount"], 409606);
        let invalid = json!({"choices":[{"message":{"tool_calls":[{"function":{"name":"read","arguments":"{"}}]}}]});
        assert!(translate_reply(&invalid, LlmProtocol::Openai).is_err());
    }

    #[tokio::test]
    async fn gemini_lease_isolates_settings_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&path).unwrap();
        let original = r#"{"modelProvider":"original","customModelsConfig":{},"theme":"test"}"#;
        std::fs::write(path.join("settings.json"), original).unwrap();
        let mut command = std::process::Command::new("agy");
        command
            .env("HOME", root.path())
            .env("USERPROFILE", root.path());
        let proxy = super::super::LlmProxy::start().await.unwrap();
        let binding = proxy
            .bind_session_lease_for_agent(
                "test",
                "antigravity",
                provider("anthropic"),
                None,
                &command,
            )
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (key, expected) in [
            ("invalid", "PROXY_REQUEST"),
            (binding.token.as_str(), "REQUEST_TRANSLATION"),
        ] {
            let response = client
                .post(format!(
                    "{}/v1beta/models/test:generateContent",
                    proxy.base_url()
                ))
                .header("x-goog-api-key", key)
                .body("invalid")
                .send()
                .await
                .unwrap();
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"]["details"][0]["reason"], expected);
            assert!(!body.to_string().contains(&binding.token));
        }
        assert_eq!(binding.routed_model.as_deref(), Some("test-model"));
        assert_eq!(binding.env["GOOGLE_GEMINI_BASE_URL"], proxy.base_url());
        assert_eq!(binding.env["GEMINI_API_KEY"], binding.token);
        assert_eq!(binding.args[0], "--cli_dir_name");
        let dir = path.join(&binding.args[1]);
        let cfg: Value =
            serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(cfg["modelProvider"], "gemini");
        assert_eq!(cfg["theme"], "test");
        assert!(cfg.get("customModelsConfig").is_none());
        let slot = super::super::lookup_lease(&proxy.leases, &binding.token)
            .unwrap()
            .gemini_usage
            .unwrap();
        slot.record(&json!({"input_tokens":10,"output_tokens":3}), true);
        assert_eq!(proxy.gemini_usage(&binding.token).unwrap()["used"], 13);
        proxy.revoke_token(&binding.token);
        slot.record(&json!({"input_tokens":20,"output_tokens":3}), true);
        assert!(proxy.gemini_usage(&binding.token).is_none());
        assert!(!dir.exists());
        assert_eq!(
            std::fs::read_to_string(path.join("settings.json")).unwrap(),
            original
        );
    }
}
