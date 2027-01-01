//! Translates Responses requests and replies for Anthropic Messages providers.

use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};

mod reply;
mod request;

use reply::{Event, Reply, StreamState};

#[cfg(test)]
pub(crate) use request::responses_req_to_anthropic;
pub(crate) use request::responses_req_to_anthropic_with_max_output;
use request::BridgeRequest;

const RESP_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SSE_EVENT_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub(crate) fn is_responses_path(raw_target: &str) -> bool {
    let path = raw_target.split('?').next().unwrap_or(raw_target);
    matches!(path, "/v1/responses" | "/responses")
}

async fn write<W: AsyncWrite + Unpin>(sock: &mut W, parts: &[&[u8]]) -> Result<(), String> {
    tokio::time::timeout(RESP_WRITE_TIMEOUT, async {
        for part in parts {
            sock.write_all(part).await?;
        }
        sock.flush().await
    })
    .await
    .map_err(|_| "write Responses reply timed out".to_string())?
    .map_err(|err| format!("write Responses reply: {err}"))
}

async fn write_json<W: AsyncWrite + Unpin>(
    sock: &mut W,
    status: &str,
    payload: Value,
) -> Result<(), String> {
    let body = payload.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    write(sock, &[head.as_bytes(), body.as_bytes()]).await
}

pub(crate) async fn write_request_error<W: AsyncWrite + Unpin>(
    sock: &mut W,
    message: &str,
) -> Result<(), String> {
    write_json(sock, "400 Bad Request", json!({
        "error": {"type": "invalid_request_error", "code": null, "param": null, "message": message}
    })).await
}

#[derive(Default)]
pub(crate) struct SseDecoder {
    accept_done: bool,
    line: Vec<u8>,
    data: String,
    event: String,
    event_bytes: usize,
    skip_lf: bool,
    at_start: bool,
}

impl SseDecoder {
    pub(crate) fn for_gemini_bridge() -> Self {
        Self { at_start: true, accept_done: true, ..Self::default() }
    }

    pub(crate) fn push(&mut self, fragment: &[u8]) -> Result<Option<Value>, String> {
        if self.skip_lf && fragment == b"\n" {
            self.skip_lf = false;
            return Ok(None);
        }
        self.skip_lf = false;
        self.event_bytes += fragment.len();
        if self.event_bytes > MAX_SSE_EVENT_BYTES {
            return Err("upstream SSE event exceeds size limit".into());
        }
        let end = fragment.last().is_some_and(|b| matches!(b, b'\n' | b'\r'));
        self.line
            .extend_from_slice(&fragment[..fragment.len() - usize::from(end)]);
        if !end {
            return Ok(None);
        }
        self.skip_lf = fragment.ends_with(b"\r");
        let line = std::str::from_utf8(&self.line).map_err(|_| "upstream SSE is not UTF-8")?;
        let line = if self.at_start {
            self.at_start = false;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        let mut result = None;
        if line.is_empty() {
            self.event_bytes = 0;
            let data = std::mem::take(&mut self.data);
            let event = std::mem::take(&mut self.event);
            if self.accept_done && data.trim() == "[DONE]" {
                result = Some(json!("[DONE]"));
            } else if !data.is_empty() {
                let mut payload: Value = serde_json::from_str(&data)
                    .map_err(|err| format!("invalid upstream SSE JSON: {err}"))?;
                if !payload.is_object() {
                    return Err("upstream SSE payload must be an object".into());
                }
                if !event.is_empty() && event != "message" {
                    if !payload["type"].is_null() && payload["type"] != event {
                        return Err("upstream SSE event name does not match payload type".into());
                    }
                    payload["type"] = json!(event);
                }
                result = Some(payload);
            }
        } else {
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match key {
                "event" => self.event = value.to_string(),
                "data" => {
                    self.data.push_str(value);
                    self.data.push('\n');
                }
                _ => {}
            }
        }
        self.line.clear();
        Ok(result)
    }
}

async fn write_events<W: AsyncWrite + Unpin>(
    sock: &mut W,
    sequence: &mut u64,
    events: impl IntoIterator<Item = Event>,
) -> Result<(), String> {
    for (name, mut payload) in events {
        payload["type"] = json!(name);
        payload["sequence_number"] = json!(*sequence);
        *sequence += 1;
        let data = format!("event: {name}\ndata: {payload}\n\n");
        let size = format!("{:x}\r\n", data.len());
        write(sock, &[size.as_bytes(), data.as_bytes(), b"\r\n"]).await?;
    }
    Ok(())
}

async fn response_chunk(
    resp: &mut reqwest::Response,
) -> Result<Option<impl AsRef<[u8]> + use<>>, String> {
    resp.chunk().await.map_err(|err| {
        if err.is_timeout() {
            "upstream Messages reply timed out waiting for more data".into()
        } else {
            format!("read upstream Messages reply: {}", err.without_url())
        }
    })
}

async fn read_json_reply(
    mut resp: reqwest::Response,
    req: &BridgeRequest,
) -> Result<Value, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response_chunk(&mut resp).await? {
        let chunk = chunk.as_ref();
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("upstream Messages reply exceeds size limit".into());
        }
        bytes.extend_from_slice(chunk);
    }
    let msg: Value = serde_json::from_slice(&bytes)
        .map_err(|err| format!("invalid upstream Messages JSON: {err}"))?;
    Reply::new(req).read_json(&msg)
}

pub(crate) async fn stream_anthropic_to_responses<W: AsyncWrite + Unpin>(
    mut resp: reqwest::Response,
    req: &BridgeRequest,
    sock: &mut W,
) -> Result<(), String> {
    if !req.stream {
        return match read_json_reply(resp, req).await {
            Ok(reply) => write_json(sock, "200 OK", reply).await,
            Err(message) => write_json(
                sock,
                "502 Bad Gateway",
                json!({
                    "error": {"type": "server_error", "code": "server_error", "message": message}
                }),
            )
            .await,
        };
    }

    write(sock, &[b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"]).await?;
    let mut decoder = SseDecoder {
        at_start: true,
        ..SseDecoder::default()
    };
    let mut stream = StreamState::new(req);
    let mut sequence = 0;
    let mut total_bytes = 0;

    let failure = 'read: loop {
        let chunk = match response_chunk(&mut resp).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break Some("upstream SSE ended before message_stop".to_string()),
            Err(error) => break Some(error),
        };
        for fragment in chunk
            .as_ref()
            .split_inclusive(|b| matches!(b, b'\r' | b'\n'))
        {
            total_bytes += fragment.len();
            if total_bytes > MAX_RESPONSE_BYTES {
                break 'read Some("upstream SSE reply exceeds size limit".into());
            }
            let payload = match decoder.push(fragment) {
                Ok(Some(payload)) => payload,
                Ok(None) => continue,
                Err(error) => break 'read Some(error),
            };
            match stream.handle(payload) {
                Ok((events, done)) => {
                    write_events(sock, &mut sequence, events).await?;
                    if done {
                        break 'read None;
                    }
                }
                Err(error) => break 'read Some(error),
            }
        }
    };
    if let Some(error) = failure {
        write_events(sock, &mut sequence, [stream.abort(&error)]).await?;
    }
    write(sock, &[b"0\r\n\r\n"]).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::oneshot;

    async fn accept_http(listener: TcpListener) -> (TcpStream, Vec<u8>) {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        let mut length = 0;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await.unwrap();
        (reader.into_inner(), body)
    }

    async fn exchange(
        stream: bool,
        parts: &[&[u8]],
        gate: Option<(usize, &str)>,
    ) -> (reqwest::StatusCode, Vec<u8>) {
        let request = json!({
            "model": "fallback", "input": "Hello", "stream": stream,
            "tools": [{"type": "function", "name": "lookup"}],
        });
        let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        exchange_with(&request, parts, gate).await
    }

    async fn exchange_with(
        request: &BridgeRequest,
        parts: &[&[u8]],
        gate: Option<(usize, &str)>,
    ) -> (reqwest::StatusCode, Vec<u8>) {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}/v1/messages", upstream.local_addr().unwrap());
        let bridge_url = format!("http://{}/v1/responses", bridge.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (delta_seen, delta_wait) = oneshot::channel();

        let serve = async {
            let (mut socket, body) = accept_http(upstream).await;
            assert_eq!(body, request.body);
            let mime = if request.stream {
                "text/event-stream"
            } else {
                "application/json"
            };
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            ).as_bytes()).await.unwrap();
            let mut wire = Vec::new();
            let mut delta_wait = Some(delta_wait);
            for (idx, part) in parts.iter().enumerate() {
                if gate.is_some_and(|(pause_before, _)| idx == pause_before) {
                    socket.write_all(&wire).await.unwrap();
                    wire.clear();
                    delta_wait.take().unwrap().await.unwrap();
                }
                wire.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                wire.extend_from_slice(part);
                wire.extend_from_slice(b"\r\n");
            }
            wire.extend_from_slice(b"0\r\n\r\n");
            socket.write_all(&wire).await.unwrap();
        };
        let translate = async {
            let (mut socket, _) = accept_http(bridge).await;
            let source = client
                .post(upstream_url)
                .body(request.body.clone())
                .send()
                .await
                .unwrap();
            stream_anthropic_to_responses(source, request, &mut socket)
                .await
                .unwrap();
        };
        let receive = async {
            let mut response = client.post(bridge_url).send().await.unwrap();
            let status = response.status();
            let mut bytes = Vec::new();
            let mut delta_seen = Some(delta_seen);
            while let Some(chunk) = response.chunk().await.unwrap() {
                bytes.extend_from_slice(&chunk);
                if let Some((_, marker)) = gate
                    && let Some(sender) = delta_seen.take_if(|_| {
                        bytes
                            .windows(marker.len())
                            .any(|window| window == marker.as_bytes())
                    })
                {
                    sender.send(()).unwrap();
                }
            }
            (status, bytes)
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let ((), (), response) = tokio::join!(serve, translate, receive);
            response
        })
        .await
        .unwrap()
    }

    fn event(kind: &str, mut payload: Value) -> String {
        payload["type"] = json!(kind);
        format!("event: {kind}\ndata: {payload}\n\n")
    }

    fn events(body: &[u8]) -> Vec<Value> {
        std::str::from_utf8(body)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect()
    }

    fn message_start() -> String {
        event(
            "message_start",
            json!({"message": {
                "id": "msg_fixture", "model": "test-model", "content": [],
                "usage": {"input_tokens": 10, "cache_creation_input_tokens": 2, "cache_read_input_tokens": 5, "output_tokens": 1}
            }}),
        )
    }

    fn stop(reason: &str) -> String {
        [
            event(
                "message_delta",
                json!({"delta": {"stop_reason": reason}, "usage": {"output_tokens": 9}}),
            ),
            event("message_stop", json!({})),
        ]
        .concat()
    }

    #[test]
    fn maps_tools_and_multimodal_history_without_losing_data() {
        let request = json!({
            "model": "test-model",
            "instructions": "Keep the context.",
            "stream": true,
            "max_output_tokens": 200,
            "tools": [{
                "type": "function", "name": "lookup", "strict": true,
                "parameters": {"type": "object", "additionalProperties": false}
            }],
            "tool_choice": {"type": "function", "name": "lookup"},
            "parallel_tool_calls": false,
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "More context."}]},
                {"role": "user", "content": [
                    {"type": "input_text", "text": "第一行\n第二行"},
                    {"type": "input_image", "image_url": "https://example.com/example.png"}
                ]},
                {"type": "function_call", "id": "fc_item", "call_id": "call_one", "name": "lookup", "arguments": "{\"key\":\"中文\"}"},
                {"role": "user", "content": "Check the result."},
                {"type": "function_call_output", "call_id": "call_one", "output": [
                    {"type": "input_text", "text": "联机"},
                    {"type": "input_image", "image_url": "data:image/png;base64,aGVsbG8="}
                ]}
            ]
        });
        let bridge = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let mapped: Value = serde_json::from_slice(&bridge.body).unwrap();
        assert!(bridge.stream);
        assert_eq!(bridge.model, "test-model");
        assert_eq!(mapped["system"], "Keep the context.\n\nMore context.");
        assert_eq!(mapped["max_tokens"], 200);
        assert_eq!(mapped["tools"][0]["strict"], true);
        assert_eq!(
            mapped["tools"][0]["input_schema"],
            request["tools"][0]["parameters"]
        );
        assert_eq!(
            mapped["tool_choice"],
            json!({"type":"tool", "name":"lookup", "disable_parallel_tool_use":true})
        );
        assert_eq!(
            mapped["messages"][0]["content"][0]["text"],
            "第一行\n第二行"
        );
        assert_eq!(
            mapped["messages"][0]["content"][1]["source"]["url"],
            "https://example.com/example.png"
        );
        assert_eq!(mapped["messages"][1]["content"][0]["id"], "call_one");
        assert_eq!(
            mapped["messages"][1]["content"][0]["input"],
            json!({"key": "中文"})
        );
        let user = &mapped["messages"][2]["content"];
        assert_eq!(user[0]["tool_use_id"], "call_one");
        assert_eq!(user[0]["content"][0]["text"], "联机");
        assert_eq!(
            user[0]["content"][1]["source"],
            json!({"type":"base64", "media_type":"image/png", "data":"aGVsbG8="})
        );
        assert_eq!(user[1]["text"], "Check the result.");
    }

    #[test]
    fn rejects_unsupported_or_malformed_request_content() {
        for (item, error) in [
            (
                json!({"type": "function_call", "call_id":"x", "name":"lookup", "arguments":"{\"broken\":"}),
                "JSON object",
            ),
            (
                json!({"type": "function_call_output", "output": "missing id"}),
                "call_id",
            ),
            (
                json!({"role":"user","content":[{"type":"input_image","file_id":"asset"}]}),
                "image_url",
            ),
            (
                json!({"role":"user","content":[{"type":"input_file","file_id":"asset"}]}),
                "input_file",
            ),
        ] {
            let request = json!({"model":"m", "input":[{"role":"user","content":"Hello"}, item]});
            assert!(
                responses_req_to_anthropic(request.to_string().as_bytes())
                    .err()
                    .unwrap()
                    .contains(error)
            );
        }
    }

    #[tokio::test]
    async fn bridges_default_codex_namespace_and_replays_the_tool_result() {
        let mut request = json!({
            "model": "test-model",
            "stream": true,
            "store": false,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "reasoning": {"effort": "medium", "summary": "auto"},
            "include": ["reasoning.encrypted_content"],
            "tools": [
                {"type": "function", "name": "status", "parameters": {"type": "object"}},
                {"type": "namespace", "name": "goals", "tools": [
                    {"type": "function", "name": "status", "parameters": {"type": "object"}}
                ]},
                {"type": "web_search", "external_web_access": false}
            ],
            "input": [
                {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "Use available tools."}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Check the goal."}]}
            ]
        });
        let bridge = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let mapped: Value = serde_json::from_slice(&bridge.body).unwrap();
        assert_eq!(mapped["tools"].as_array().unwrap().len(), 2);
        assert_eq!(mapped["tools"][0]["name"], "status");
        let alias = mapped["tools"][1]["name"].as_str().unwrap();
        assert_ne!(alias, "status");
        let body = [
            message_start(),
            event("content_block_start", json!({"index":0, "content_block":{"type":"tool_use", "id":"tool_one", "name":alias, "input":{}}})),
            event("content_block_stop", json!({"index":0})),
            stop("tool_use"),
        ].concat();
        let (_, body) = exchange_with(&bridge, &[body.as_bytes()], None).await;
        let events = events(&body);
        let item = &events.last().unwrap()["response"]["output"][0];
        assert_eq!(item["namespace"], "goals");
        assert_eq!(item["name"], "status");
        assert_eq!(item["call_id"], "tool_one");
        let input = request["input"].as_array_mut().unwrap();
        input.push(item.clone());
        input.push(
            json!({"type": "function_call_output", "call_id": "tool_one", "output": "ready"}),
        );
        let next = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let next: Value = serde_json::from_slice(&next.body).unwrap();
        assert_eq!(next["messages"][1]["content"][0]["name"], alias);
        assert_eq!(next["messages"][2]["content"][0]["tool_use_id"], "tool_one");
        assert_eq!(next["messages"][2]["content"][0]["content"], "ready");
    }

    #[test]
    fn declines_forced_hosted_tools_without_blocking_optional_tools() {
        let mut request = json!({
            "model": "test-model", "input": "Hello", "tool_choice": "auto",
            "tools": [{"type": "web_search", "external_web_access": false}]
        });
        let mapped = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let mapped: Value = serde_json::from_slice(&mapped.body).unwrap();
        assert!(mapped["tools"].is_null());
        for forced in [json!("required"), json!({"type":"web_search"})] {
            request["tool_choice"] = forced;
            assert!(responses_req_to_anthropic(request.to_string().as_bytes()).is_err());
        }
    }

    fn tool_policy_request() -> Value {
        json!({
            "model": "test-model",
            "input": [
                {"role": "user", "content": "Run the previous tool."},
                {"type": "function_call", "call_id": "old_call", "name": "retired", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "old_call", "output": "complete"},
                {"role": "user", "content": "Answer using the current tools."}
            ],
            "tools": [
                {"type": "function", "name": "lookup"},
                {"type": "namespace", "name": "first", "tools": [{"type": "custom", "name": "lookup"}]},
                {"type": "namespace", "name": "second", "tools": [{"type": "custom", "name": "lookup"}]}
            ]
        })
    }

    #[test]
    fn rejects_invalid_tool_selection_and_parallel_flag() {
        let mut request = tool_policy_request();
        for choice in [
            json!({"type": "custom", "name": "lookup"}),
            json!({"type": "function", "name": "lookup", "namespace": "first"}),
            json!({"type": "custom", "name": "lookup", "namespace": "missing"}),
            json!({"type": "function", "name": "retired"}),
        ] {
            request["tool_choice"] = choice;
            assert!(responses_req_to_anthropic(request.to_string().as_bytes()).is_err());
        }
        request["tool_choice"] = json!("auto");
        for parallel in [json!("false"), json!(1), json!({})] {
            request["parallel_tool_calls"] = parallel;
            assert_eq!(
                responses_req_to_anthropic(request.to_string().as_bytes())
                    .err()
                    .as_deref(),
                Some("parallel_tool_calls must be a boolean")
            );
        }
    }

    async fn exchange_message(
        request: &BridgeRequest,
        blocks: &[Value],
        reason: &str,
    ) -> (reqwest::StatusCode, Vec<u8>) {
        let wire = if request.stream {
            let mut wire = message_start();
            for (index, block) in blocks.iter().enumerate() {
                wire.push_str(&event(
                    "content_block_start",
                    json!({"index": index, "content_block": block}),
                ));
                wire.push_str(&event("content_block_stop", json!({"index": index})));
            }
            wire.push_str(&stop(reason));
            wire
        } else {
            json!({"id":"msg_fixture", "stop_reason":reason, "content":blocks}).to_string()
        };
        exchange_with(request, &[wire.as_bytes()], None).await
    }

    fn upstream_tool_call(request: &Value, tool: usize, id: &str) -> Value {
        let input = if tool == 0 {
            json!({})
        } else {
            json!({"input": "example"})
        };
        json!({"type":"tool_use", "id":id, "name":request["tools"][tool]["name"], "input":input})
    }

    #[tokio::test]
    async fn rejects_forbidden_wrong_or_extra_calls_before_emitting_them() {
        let function = json!({"type": "function", "name": "lookup"});
        let custom = json!({"type": "custom", "name": "lookup", "namespace": "first"});
        for stream in [false, true] {
            for (choice, parallel, calls, allowed, error) in [
                (json!("none"), true, &[0][..], 0, "tools were forbidden"),
                (function.clone(), true, &[1], 0, "a different tool"),
                (custom.clone(), true, &[0], 0, "a different tool"),
                (custom.clone(), true, &[2], 0, "a different tool"),
                (json!("auto"), false, &[0, 0], 1, "multiple tool calls"),
                (json!("required"), false, &[0, 1], 1, "multiple tool calls"),
            ] {
                let mut request = tool_policy_request();
                request["stream"] = json!(stream);
                request["tool_choice"] = choice;
                request["parallel_tool_calls"] = json!(parallel);
                let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
                let messages: Value = serde_json::from_slice(&request.body).unwrap();
                let blocks: Vec<_> = calls
                    .iter()
                    .enumerate()
                    .map(|(index, tool)| {
                        let id = if index < allowed {
                            "accepted_call"
                        } else {
                            "rejected_call"
                        };
                        upstream_tool_call(&messages, *tool, id)
                    })
                    .collect();
                let (status, body) = exchange_message(&request, &blocks, "tool_use").await;
                assert!(
                    !std::str::from_utf8(&body)
                        .unwrap()
                        .contains("rejected_call")
                );
                if stream {
                    assert_eq!(status, reqwest::StatusCode::OK);
                    let events = events(&body);
                    let terminal = events.last().unwrap();
                    assert_eq!(terminal["type"], "response.failed");
                    assert!(
                        terminal["response"]["error"]["message"]
                            .as_str()
                            .unwrap()
                            .contains(error)
                    );
                    assert_eq!(
                        events
                            .iter()
                            .filter(|event| event["type"] == "response.output_item.added")
                            .count(),
                        allowed
                    );
                    assert!(
                        !events
                            .iter()
                            .any(|event| event["type"] == "response.completed")
                    );
                } else {
                    assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
                    let reply: Value = serde_json::from_slice(&body).unwrap();
                    assert!(reply["error"]["message"].as_str().unwrap().contains(error));
                    assert!(reply.get("output").is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn requires_a_current_call_for_success_and_preserves_incomplete_replies() {
        let function = json!({"type": "function", "name": "lookup"});
        let custom = json!({"type": "custom", "name": "lookup", "namespace": "first"});
        for stream in [false, true] {
            for (choice, parallel, calls, reason, expected) in [
                (json!("none"), true, &[][..], "end_turn", "completed"),
                (json!("required"), true, &[], "end_turn", "failed"),
                (function.clone(), false, &[], "stop_sequence", "failed"),
                (custom.clone(), true, &[], "tool_use", "failed"),
                (json!("required"), true, &[], "max_tokens", "incomplete"),
                (custom.clone(), true, &[], "refusal", "incomplete"),
                (function.clone(), false, &[0], "tool_use", "completed"),
                (custom.clone(), true, &[1], "tool_use", "completed"),
                (json!("required"), true, &[0, 1], "tool_use", "completed"),
            ] {
                let mut request = tool_policy_request();
                request["stream"] = json!(stream);
                request["tool_choice"] = choice;
                request["parallel_tool_calls"] = json!(parallel);
                let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
                let messages: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(messages["messages"][1]["content"][0]["name"], "retired");
                let mut blocks = vec![json!({"type":"text", "text":"Answer."})];
                for tool in calls {
                    blocks.push(upstream_tool_call(
                        &messages,
                        *tool,
                        &format!("new_call_{tool}"),
                    ));
                }
                let (status, body) = exchange_message(&request, &blocks, reason).await;
                let response = if stream {
                    assert_eq!(status, reqwest::StatusCode::OK);
                    let events = events(&body);
                    let terminal = events.last().unwrap();
                    assert_eq!(terminal["type"], format!("response.{expected}"));
                    terminal["response"].clone()
                } else {
                    let expected_status = if expected == "failed" {
                        reqwest::StatusCode::BAD_GATEWAY
                    } else {
                        reqwest::StatusCode::OK
                    };
                    assert_eq!(status, expected_status);
                    serde_json::from_slice(&body).unwrap()
                };
                if expected == "failed" {
                    assert!(
                        response["error"]["message"]
                            .as_str()
                            .unwrap()
                            .contains("without a required tool call")
                    );
                } else {
                    assert_eq!(response["status"], expected);
                    let output = response["output"].as_array().unwrap();
                    assert_eq!(output.len(), 1 + calls.len());
                    for (item, tool) in output[1..].iter().zip(calls) {
                        assert_eq!(item["call_id"], format!("new_call_{tool}"));
                        assert_eq!(item["name"], "lookup");
                        assert_eq!(
                            item["namespace"],
                            if *tool == 0 {
                                json!(null)
                            } else {
                                json!("first")
                            }
                        );
                    }
                }
            }
        }
    }

    fn title_request() -> Value {
        json!({
            "model": "test-model", "stream": true,
            "input": [
                {"type": "additional_tools", "role": "developer", "tools": [
                    {"type": "namespace", "name": "functions", "tools": [
                        {"type": "custom", "name": "exec", "format": {"type": "text"}},
                        {"type": "function", "name": "wait", "parameters": {"type": "object"}}
                    ]}
                ]},
                {"role": "user", "content": "Give this conversation a title."},
            ],
            "text": {"verbosity": "low", "format": {
                "type": "json_schema", "name": "title_format", "strict": true,
                "schema": {"type": "object", "properties": {"title": {"type": "string", "minLength": 1}},
                    "required": ["title"], "additionalProperties": false},
            }},
        })
    }

    #[test]
    fn structured_format_rejects_unsupported_and_malformed_parameters() {
        let request = title_request();
        for text in [
            json!("json_schema"),
            json!({"format":{"type":"json_object"}}),
            json!({"format":{"type":"text","strict":true}}),
            json!({"format":{"type":"json_schema","schema":[]}}),
            json!({"format":{"type":"json_schema","schema":{},"strict":"yes"}}),
            json!({"format":{"type":"json_schema","schema":{},"unknown":true}}),
            json!({"format":{"type":"json_schema","schema":{}},"extra":"unsupported"}),
            json!({"format":{"type":"json_schema","schema":{}},"verbosity":"invalid"}),
        ] {
            let mut invalid = request.clone();
            invalid["text"] = text;
            assert!(responses_req_to_anthropic(invalid.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn strict_schema_rejects_invalid_and_external_references_without_echoing_them() {
        for schema in [
            json!({"type": "private-invalid-type"}),
            json!({"required": ["title", 3]}),
            json!({"$ref": "#/$defs/missing-private-schema"}),
            json!({"$ref": "https://invalid.invalid/private-schema"}),
            json!({"$ref": "file:///private-schema.json"}),
        ] {
            let mut request = title_request();
            request["text"]["format"]["schema"] = schema;
            assert_eq!(
                responses_req_to_anthropic(request.to_string().as_bytes())
                    .err()
                    .as_deref(),
                Some("text.format.schema must be a valid JSON Schema with no external references")
            );
        }
    }

    #[test]
    fn developer_declaration_preserves_tool_names_and_rejects_a_broader_scope() {
        let mut request = title_request();
        request["tool_choice"] = json!("none");
        let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let messages: Value = serde_json::from_slice(&translated.body).unwrap();
        let tools = messages["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert!(
            tools[0]["name"]
                .as_str()
                .unwrap()
                .starts_with("functions__exec_")
        );
        assert!(
            tools[1]["name"]
                .as_str()
                .unwrap()
                .starts_with("functions__wait_")
        );
        assert_eq!(
            tools[0]["input_schema"]["properties"]["input"]["type"],
            "string"
        );
        assert_eq!(messages["tool_choice"], json!({"type": "none"}));

        let mut duplicate = request.clone();
        duplicate["tools"] = request["input"][0]["tools"].clone();
        let mut tool_history = request.clone();
        tool_history["input"].as_array_mut().unwrap().insert(
            1,
            json!({"type": "function_call", "call_id": "call_1", "name": "wait", "arguments": "{}"}),
        );
        let mut late = request.clone();
        late["input"].as_array_mut().unwrap().swap(0, 1);
        let mut wrong_role = request.clone();
        wrong_role["input"][0]["role"] = json!("user");
        let mut unknown_tool = request.clone();
        unknown_tool["input"][0]["tools"][0]["tools"][0]["type"] = json!("web_search");
        let mut deferred_tool = request.clone();
        deferred_tool["input"][0]["tools"][0]["tools"][0]["defer_loading"] = json!(true);
        let mut required_tool = request;
        required_tool["tool_choice"] = json!("required");
        for invalid in [
            duplicate,
            tool_history,
            late,
            wrong_role,
            unknown_tool,
            deferred_tool,
            required_tool,
        ] {
            assert!(responses_req_to_anthropic(invalid.to_string().as_bytes()).is_err());
        }

        // Multi-turn structured Guardian Review (`codex-auto-review`) carries prior
        // assistant verdict messages and reasoning items after a leading developer
        // `additional_tools` declaration, with `tool_choice: none`.
        let mut guardian_followup = title_request();
        guardian_followup["input"] = json!([
            guardian_followup["input"][0].clone(),
            {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "Judge planned action."}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Action 1"}]},
            {"type": "reasoning", "id": "rs_resp_1", "summary": [], "content": [{"type": "reasoning_text", "text": "Low risk"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"title\":\"allow\"}"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Continue the same review conversation. Action 2"}]}
        ]);
        let guardian_bridged =
            responses_req_to_anthropic(guardian_followup.to_string().as_bytes()).unwrap();
        let guardian_body: Value = serde_json::from_slice(&guardian_bridged.body).unwrap();
        assert_eq!(guardian_body["tool_choice"], json!({"type": "none"}));
        let guardian_msgs = guardian_body["messages"].as_array().unwrap();
        assert_eq!(guardian_msgs.len(), 3);
        assert_eq!(guardian_msgs[0]["role"], "user");
        assert_eq!(guardian_msgs[1]["role"], "assistant");
        assert_eq!(guardian_msgs[2]["role"], "user");
    }

    #[tokio::test]
    async fn structured_title_passes_original_schema_and_releases_only_complete_json() {
        let request = title_request();
        let schema = request["text"]["format"]["schema"].clone();
        let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let messages: Value = serde_json::from_slice(&translated.body).unwrap();
        assert_eq!(
            messages["output_config"],
            json!({"format":{"type":"json_schema","schema":schema}})
        );
        let body = [
            message_start(),
            event(
                "content_block_start",
                json!({"index":0,"content_block":{"type":"text","text":""}}),
            ),
            event(
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":"{\"title\":\"Conversation"}}),
            ),
            event(
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":" title\"}"}}),
            ),
            event("content_block_stop", json!({"index":0})),
            stop("end_turn"),
        ]
        .concat();
        let (_, reply) = exchange_with(&translated, &[body.as_bytes()], None).await;
        let reply = events(&reply);
        assert_eq!(reply.last().unwrap()["type"], "response.completed");
        assert_eq!(
            reply.last().unwrap()["response"]["output"][0]["content"][0]["text"],
            r#"{"title":"Conversation title"}"#
        );
        assert_eq!(
            reply
                .iter()
                .filter(|ev| ev["type"] == "response.output_text.delta")
                .count(),
            1
        );

        let mut nonstream = request;
        nonstream["stream"] = json!(false);
        let translated = responses_req_to_anthropic(nonstream.to_string().as_bytes()).unwrap();
        let source = json!({"id":"msg_title","stop_reason":"end_turn","content":[
            {"type":"text","text":r#"{"title":"Conversation title"}"#},
        ]})
        .to_string();
        let (_, reply) = exchange_with(&translated, &[source.as_bytes()], None).await;
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(reply["status"], "completed");
        assert_eq!(
            reply["output"][0]["content"][0]["text"],
            r#"{"title":"Conversation title"}"#
        );
    }

    #[tokio::test]
    async fn strict_schema_rejects_valid_json_that_does_not_match_its_shape() {
        let mut request = title_request();
        request["text"]["format"]["schema"] = json!({
            "type": "object",
            "required": ["title", "summary"],
            "additionalProperties": false,
            "properties": {
                "title": {"type": "string", "minLength": 1},
                "summary": {"$ref": "#/$defs/summary"},
            },
            "$defs": {
                "summary": {
                    "type": "object",
                    "required": ["sections"],
                    "properties": {"sections":{"type":"integer","minimum": 1}},
                    "additionalProperties": false,
                }
            },
        });
        let valid = r#"{"title":"Conversation","summary":{"sections":2}}"#;
        for stream in [true, false] {
            request["stream"] = json!(stream);
            let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
            for text in [
                valid,
                "{}",
                "[]",
                r#"{"title":"Conversation","summary":{"sections":"two"}}"#,
                r#"{"title":"Conversation","summary":{"sections":0}}"#,
            ] {
                let block = json!({"type":"text","text":text});
                let body = if stream {
                    [
                        message_start(),
                        event(
                            "content_block_start",
                            json!({"index":0,"content_block":block}),
                        ),
                        event("content_block_stop", json!({"index":0})),
                        stop("end_turn"),
                    ]
                    .concat()
                } else {
                    json!({"id":"msg_title","stop_reason":"end_turn","content":[block]}).to_string()
                };
                let (status, body) = exchange_with(&translated, &[body.as_bytes()], None).await;
                if stream {
                    assert_eq!(status, reqwest::StatusCode::OK);
                    let reply = events(&body);
                    let terminal = reply.last().unwrap();
                    if text == valid {
                        assert_eq!(terminal["type"], "response.completed");
                        assert_eq!(
                            terminal["response"]["output"][0]["content"][0]["text"],
                            text
                        );
                    } else {
                        assert_eq!(terminal["type"], "response.failed");
                        assert_eq!(terminal["response"]["output"], json!([]));
                        assert_eq!(
                            terminal["response"]["error"]["message"],
                            "upstream Messages JSON did not match the requested schema"
                        );
                        assert!(reply.iter().all(|event| !matches!(
                            event["type"].as_str(),
                            Some(
                                "response.output_item.done"
                                    | "response.output_text.delta"
                                    | "response.completed"
                            )
                        )));
                    }
                } else {
                    let reply: Value = serde_json::from_slice(&body).unwrap();
                    if text == valid {
                        assert_eq!(status, reqwest::StatusCode::OK);
                        assert_eq!(reply["status"], "completed");
                        assert_eq!(reply["output"][0]["content"][0]["text"], text);
                    } else {
                        assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
                        assert!(reply.get("output").is_none());
                        assert_eq!(
                            reply["error"]["message"],
                            "upstream Messages JSON did not match the requested schema"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn structured_refusal_or_incomplete_json_never_emits_a_done_item() {
        let translated =
            responses_req_to_anthropic(title_request().to_string().as_bytes()).unwrap();
        let prefix = [
            message_start(),
            event(
                "content_block_start",
                json!({"index":0,"content_block":{"type":"text","text":""}}),
            ),
            event(
                "content_block_delta",
                json!({"index":0,"delta":{"type":"text_delta","text":"{\"title\":\"unfinished"}}),
            ),
            event("content_block_stop", json!({"index":0})),
        ]
        .concat();
        for (ending, terminal) in [
            (stop("refusal"), "response.incomplete"),
            (stop("max_tokens"), "response.incomplete"),
            (stop("end_turn"), "response.failed"),
            (
                event(
                    "error",
                    json!({"error":{"message":"structured output unavailable"}}),
                ),
                "response.failed",
            ),
            (String::new(), "response.failed"),
        ] {
            let body = format!("{prefix}{ending}");
            let (_, reply) = exchange_with(&translated, &[body.as_bytes()], None).await;
            let reply = events(&reply);
            assert_eq!(reply.last().unwrap()["type"], terminal);
            assert_eq!(reply.last().unwrap()["response"]["output"], json!([]));
            assert!(reply.iter().all(|event| !matches!(
                event["type"].as_str(),
                Some(
                    "response.output_item.done"
                        | "response.output_text.delta"
                        | "response.completed"
                )
            )));
        }

        let mut request = title_request();
        request["stream"] = json!(false);
        let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        for (reason, expected_incomplete) in [
            ("refusal", "content_filter"),
            ("max_tokens", "max_output_tokens"),
        ] {
            let source = json!({
                "id": "msg_title",
                "stop_reason": reason,
                "content": [{"type": "text", "text": r#"{"title":"Do not release"}"#}],
            })
            .to_string();
            let (status, body) = exchange_with(&translated, &[source.as_bytes()], None).await;
            assert_eq!(status, reqwest::StatusCode::OK);
            let reply: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["status"], "incomplete");
            assert_eq!(reply["output"], json!([]));
            assert_eq!(reply["incomplete_details"]["reason"], expected_incomplete);
        }
    }

    #[tokio::test]
    async fn structured_title_rejects_tool_calls_even_after_complete_json_text() {
        for stream in [false, true] {
            let mut request = title_request();
            request["stream"] = json!(stream);
            let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
            let messages: Value = serde_json::from_slice(&translated.body).unwrap();
            let blocks = [
                json!({"type":"text", "text":r#"{"title":"Premature title"}"#}),
                json!({"type":"tool_use","id":"toolu_unexpected","name":messages["tools"][0]["name"],"input":{"input":"do nothing"}}),
            ];
            for reason in ["tool_use", "refusal"] {
                let (status, reply) = exchange_message(&translated, &blocks, reason).await;
                if stream {
                    let events = events(&reply);
                    assert_eq!(events.len(), 3);
                    assert_eq!(events[2]["type"], "response.failed");
                    assert_eq!(events[2]["response"]["output"], json!([]));
                } else {
                    assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
                    let reply: Value = serde_json::from_slice(&reply).unwrap();
                    assert!(
                        reply["error"]["message"]
                            .as_str()
                            .unwrap()
                            .contains("tools were forbidden")
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn structured_responses_only_complete_calls_to_currently_declared_tools() {
        let history = json!([
            {"role":"user", "content":"Run the earlier tool."},
            {"type":"function_call", "call_id":"past_call", "name":"retired", "arguments":"{}"},
            {"type":"function_call_output", "call_id":"past_call", "output":"done"}
        ]);
        let tools = json!([{"type":"function", "name":"lookup"}]);
        let error = "upstream Messages returned an undeclared tool call";
        for stream in [true, false] {
            for (input, declared, name, accepted) in [
                (json!("Answer."), None, "unlisted", false),
                (json!("Answer."), Some(tools.clone()), "unlisted", false),
                (history.clone(), None, "retired", false),
                (history.clone(), Some(tools.clone()), "retired", false),
                (history.clone(), Some(tools.clone()), "lookup", true),
            ] {
                let has_history = input.is_array();
                let mut request = json!({
                    "model":"test-model", "input":input, "stream":stream,
                    "text":{"format":{
                        "type":"json_schema", "name":"answer", "strict":true,
                        "schema":{"type":"object","required":["answer"],"properties":{"answer":{"type":"string"}}},
                    }},
                });
                if let Some(tools) = declared {
                    request["tools"] = tools;
                }
                let translated =
                    responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
                if has_history {
                    let messages: Value = serde_json::from_slice(&translated.body).unwrap();
                    assert_eq!(messages["messages"][1]["content"][0]["name"], "retired");
                    assert_eq!(
                        messages["messages"][2]["content"][0]["tool_use_id"],
                        "past_call"
                    );
                }
                let call = json!({"type":"tool_use","name":name,"id":"next_call","input":{}});
                let upstream = if stream {
                    [
                        message_start(),
                        event(
                            "content_block_start",
                            json!({"index":0,"content_block":call}),
                        ),
                        event("content_block_stop", json!({"index":0})),
                        stop("tool_use"),
                    ]
                    .concat()
                } else {
                    json!({"id":"msg_fixture","stop_reason":"tool_use","content":[call]})
                        .to_string()
                };
                let (status, body) = exchange_with(&translated, &[upstream.as_bytes()], None).await;
                if stream {
                    assert_eq!(status, reqwest::StatusCode::OK);
                    let events = events(&body);
                    let terminal = events.last().unwrap();
                    if accepted {
                        assert_eq!(terminal["type"], "response.completed");
                        assert_eq!(terminal["response"]["output"][0]["name"], name);
                    } else {
                        assert_eq!(terminal["type"], "response.failed");
                        assert_eq!(terminal["response"]["error"]["message"], error);
                        assert_eq!(terminal["response"]["output"], json!([]));
                        assert!(!events.iter().any(|event| matches!(
                            event["type"].as_str(),
                            Some(
                                "response.output_item.added"
                                    | "response.output_item.done"
                                    | "response.function_call_arguments.done"
                                    | "response.completed"
                            )
                        )));
                    }
                } else {
                    let reply: Value = serde_json::from_slice(&body).unwrap();
                    if accepted {
                        assert_eq!(status, reqwest::StatusCode::OK);
                        assert_eq!(reply["status"], "completed");
                        assert_eq!(reply["output"][0]["name"], name);
                    } else {
                        assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
                        assert_eq!(reply["error"]["message"], error);
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn custom_tool_input_round_trips_as_text_and_replays_its_result() {
        let grammar = "start: PATCH\nPATCH: /.+/s";
        let mut request = json!({
            "model": "test-model", "input": "Check the patch.", "stream": true,
            "tools": [{"type": "custom", "name": "apply_patch", "description": "Apply a patch",
                "format": {"type": "grammar", "syntax": "lark", "definition": grammar}}],
            "tool_choice": {"type": "custom", "name": "apply_patch"},
        });
        let stream = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let messages: Value = serde_json::from_slice(&stream.body).unwrap();
        let tool = &messages["tools"][0];
        let alias = tool["name"].as_str().unwrap();
        assert!(tool["description"].as_str().unwrap().contains(grammar));
        assert!(tool["description"].as_str().unwrap().contains("lark"));
        assert_eq!(
            tool["input_schema"]["properties"]["input"]["type"],
            "string"
        );
        assert_eq!(tool["input_schema"]["additionalProperties"], false);
        assert_eq!(
            messages["tool_choice"],
            json!({"type": "tool", "name": alias})
        );
        let input = "雪\n\"exact quotes\"\\tail ";
        let body = [
            message_start(),
            event("content_block_start", json!({"index":0,"content_block":{"type":"tool_use","id":"toolu_patch","name":alias,"input":{}}})),
            event("content_block_delta", json!({"index":0,"delta":{"type":"input_json_delta","partial_json":r#"{"input":"\u"#}})),
            event("content_block_delta", json!({"index":0,"delta":{"type":"input_json_delta","partial_json":r#"96ea\n\"exact quotes\"\\tail "}"#}})),
            event("content_block_stop", json!({"index":0})),
            stop("tool_use"),
        ].concat();
        let (_, wire) = exchange_with(&stream, &[body.as_bytes()], None).await;
        let parsed = events(&wire);
        let delta = parsed
            .iter()
            .find(|ev| ev["type"] == "response.custom_tool_call_input.delta")
            .unwrap();
        let done = parsed
            .iter()
            .find(|ev| ev["type"] == "response.custom_tool_call_input.done")
            .unwrap();
        assert_eq!(delta["delta"], input);
        assert_eq!(done["input"], input);
        assert_eq!(delta["item_id"], done["item_id"]);
        assert!(parsed.iter().all(|ev| {
            !ev["type"]
                .as_str()
                .unwrap()
                .starts_with("response.function_call_arguments")
        }));
        let item = &parsed.last().unwrap()["response"]["output"][0];
        assert_eq!(item["type"], "custom_tool_call");
        assert_eq!(item["input"], input);
        assert_eq!(item["name"], "apply_patch");
        assert_eq!(item["call_id"], "toolu_patch");
        assert_eq!(item["id"], done["item_id"]);

        request["input"] = json!([
            {"type": "message", "role": "user", "content": "Check the patch."},
            item,
            {"type":"custom_tool_call_output", "call_id":"toolu_patch", "output":"patch accepted"},
        ]);
        request["stream"] = json!(false);
        let json_request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let replayed: Value = serde_json::from_slice(&json_request.body).unwrap();
        assert_eq!(
            replayed["messages"][1]["content"][0],
            json!({
                "type":"tool_use", "id":"toolu_patch", "name":alias, "input":{"input":input},
            })
        );
        assert_eq!(
            replayed["messages"][2]["content"][0],
            json!({
                "type":"tool_result", "tool_use_id":"toolu_patch", "content":"patch accepted",
            })
        );
        let reply =
            json!({"id":"msg_patch", "model":"test-model", "stop_reason":"tool_use", "content":[
                {"type":"tool_use", "id":"toolu_patch", "name":alias, "input":{"input":input}},
            ]})
            .to_string();
        let (_, wire) = exchange_with(&json_request, &[reply.as_bytes()], None).await;
        let parsed: Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(parsed["output"][0]["type"], "custom_tool_call");
        assert_eq!(parsed["output"][0]["input"], input);
        assert_eq!(parsed["output"][0]["call_id"], "toolu_patch");
    }

    #[tokio::test]
    async fn incomplete_and_invalid_custom_inputs_never_emit_an_executable_tool() {
        let request = json!({"model":"test-model", "input":"Hello", "stream":true,
            "tools":[{"type":"custom", "name":"apply_patch"}],
        });
        let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let head = [
            message_start(),
            event("content_block_start", json!({"index":0,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{}}})),
            event("content_block_delta", json!({"index":0,"delta":{"type":"input_json_delta","partial_json":r#"{"input":"trunc"#}})),
        ].concat();
        let block_stop = event("content_block_stop", json!({"index":0}));
        for (suffix, terminal) in [
            (String::new(), "response.failed"),
            (
                format!("{block_stop}{}", stop("max_tokens")),
                "response.incomplete",
            ),
            (
                format!("{block_stop}{}", stop("tool_use")),
                "response.failed",
            ),
        ] {
            let reply = format!("{head}{suffix}");
            let (_, wire) = exchange_with(&request, &[reply.as_bytes()], None).await;
            let parsed = events(&wire);
            assert_eq!(parsed.last().unwrap()["type"], terminal);
            assert!(parsed.iter().all(|ev| !matches!(
                ev["type"].as_str(),
                Some(
                    "response.custom_tool_call_input.delta"
                        | "response.custom_tool_call_input.done"
                        | "response.output_item.done"
                )
            )));
        }
    }

    #[tokio::test]
    async fn forwards_deltas_before_upstream_finishes_and_matches_json_reply() {
        let prefix = [
            message_start(),
            event("content_block_start", json!({"index":0, "content_block":{"type":"text", "text":"开"}})),
            "event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"index\":0,\r\ndata: \"delta\":{\"type\":\"text_delta\",\"text\":\"始\\n\"}}\r\n\r\n".into(),
        ].concat();
        let suffix = [
            event("content_block_stop", json!({"index":0})),
            event("content_block_start", json!({"index":1, "content_block":{"type":"tool_use", "id":"tool_one", "name":"lookup", "input":{}}})),
            event("content_block_delta", json!({"index":1, "delta":{"type":"input_json_delta", "partial_json":"{\"key\":\"值"}})),
            event("content_block_delta", json!({"index":1, "delta":{"type":"input_json_delta", "partial_json":"\"}"}})),
            event("content_block_stop", json!({"index":1})),
            stop("tool_use"),
        ].concat().replace('\n', "\r");
        let mut parts: Vec<&[u8]> = prefix.as_bytes().chunks(1).collect();
        let pause_before = parts.len();
        parts.extend(suffix.as_bytes().chunks(4));
        let (status, body) = exchange(true, &parts, Some((pause_before, "始\\n"))).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let events = events(&body);
        assert_eq!(events[0]["type"], "response.created");
        for (sequence, event) in events.iter().enumerate() {
            assert_eq!(event["sequence_number"], sequence);
        }
        let terminal = events.last().unwrap();
        assert_eq!(terminal["type"], "response.completed");
        let response = &terminal["response"];
        assert_eq!(events[0]["response"]["id"], response["id"]);
        assert_eq!(events[0]["response"]["created_at"], response["created_at"]);
        assert_eq!(response["output"][0]["content"][0]["text"], "开始\n");
        assert_eq!(response["output"][1]["arguments"], "{\"key\":\"值\"}");
        assert_eq!(response["usage"]["input_tokens"], 17);
        assert_eq!(
            response["usage"]["input_tokens_details"]["cached_tokens"],
            5
        );
        assert_eq!(response["usage"]["total_tokens"], 26);
        let done = events
            .iter()
            .find(|event| event["type"] == "response.function_call_arguments.done")
            .unwrap();
        assert_eq!(done["item_id"], response["output"][1]["id"]);
        assert_eq!(done["arguments"], response["output"][1]["arguments"]);

        let json = json!({
            "id":"msg_fixture", "model":"test-model", "stop_reason":"tool_use",
            "content":[
                {"type":"text", "text":"开始\n"},
                {"type":"tool_use", "id":"tool_one", "name":"lookup", "input":{"key":"值"}}
            ],
            "usage":{"input_tokens":10, "cache_creation_input_tokens":2, "cache_read_input_tokens":5, "output_tokens":9}
        }).to_string();
        let (status, body) = exchange(false, &[json.as_bytes()], None).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let plain: Value = serde_json::from_slice(&body).unwrap();
        for field in ["id", "status", "model", "output", "usage"] {
            assert_eq!(plain[field], response[field]);
        }
    }

    #[tokio::test]
    async fn reports_incomplete_without_finishing_a_truncated_function_call() {
        let body = [
            message_start(),
            event("content_block_start", json!({"index":0, "content_block":{"type":"tool_use", "id":"tool_one", "name":"lookup", "input":{}}})),
            event("content_block_delta", json!({"index":0, "delta":{"type":"input_json_delta", "partial_json":"{\"key\":"}})),
            event("content_block_stop", json!({"index":0})),
        ].concat();
        let suffix = stop("max_tokens");
        let (_, result) = exchange(true, &[body.as_bytes(), suffix.as_bytes()], None).await;
        let parsed = events(&result);
        assert!(!parsed.iter().any(|event| event["type"]
            == "response.function_call_arguments.done"
            || event["type"] == "response.output_item.done"));
        let terminal = parsed.last().unwrap();
        assert_eq!(terminal["type"], "response.incomplete");
        assert_eq!(
            terminal["response"]["incomplete_details"]["reason"],
            "max_output_tokens"
        );
        assert_eq!(terminal["response"]["output"][0]["status"], "incomplete");
        assert_eq!(terminal["response"]["output"][0]["arguments"], "{\"key\":");

        let suffix = stop("tool_use");
        let (_, result) = exchange(true, &[body.as_bytes(), suffix.as_bytes()], None).await;
        let parsed = events(&result);
        assert_eq!(parsed.last().unwrap()["type"], "response.failed");
    }

    #[tokio::test]
    async fn emits_one_failure_and_never_completes_a_broken_stream() {
        let start = message_start();
        let later = stop("end_turn");
        let upstream_error = event(
            "error",
            json!({"error":{"type":"overloaded_error","message":"temporarily overloaded"}}),
        );
        let too_large = format!("data: {}", "x".repeat(MAX_SSE_EVENT_BYTES));
        for (wire, reason) in [
            (start.clone(), "ended before message_stop"),
            (
                format!("{start}event: ping\ndata: {{\n\n{later}"),
                "invalid upstream SSE JSON",
            ),
            (
                format!("{start}{upstream_error}{later}"),
                "temporarily overloaded",
            ),
            (format!("{start}{too_large}"), "exceeds size limit"),
        ] {
            let (_, body) = exchange(true, &[wire.as_bytes()], None).await;
            let parsed = events(&body);
            assert_eq!(
                parsed
                    .iter()
                    .map(|event| event["type"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "response.created",
                    "response.in_progress",
                    "response.failed"
                ]
            );
            let message = parsed[2]["response"]["error"]["message"].as_str().unwrap();
            assert!(message.contains(reason), "{message}");
        }

        let (status, body) = exchange(false, &[b"{"], None).await;
        assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("invalid upstream Messages JSON")
        );
    }

    #[tokio::test]
    async fn structured_developer_tools_sets_upstream_tool_choice_none() {
        let req_json = json!({
            "model": "claude-sonnet-4-6",
            "stream": false,
            "tool_choice": "auto",
            "text": {
                "format": {
                    "type": "json_schema",
                    "name": "verdict",
                    "schema": {
                        "type": "object",
                        "properties": { "ok": { "type": "boolean" } },
                        "required": ["ok"],
                        "additionalProperties": false
                    }
                }
            },
            "input": [
                {
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [
                        {
                            "type": "function",
                            "name": "lookup",
                            "description": "Lookup",
                            "parameters": { "type": "object", "properties": {} }
                        }
                    ]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "return verdict" }]
                }
            ]
        });
        let bridged = responses_req_to_anthropic(req_json.to_string().as_bytes()).unwrap();
        let messages: Value = serde_json::from_slice(&bridged.body).unwrap();
        assert_eq!(messages["tool_choice"], json!({"type": "none"}));
    }

    #[tokio::test]
    async fn rejects_duplicate_tool_call_ids_in_json_and_stream() {
        for stream in [false, true] {
            let mut request = tool_policy_request();
            request["stream"] = json!(stream);
            request["parallel_tool_calls"] = json!(true);
            let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
            let messages: Value = serde_json::from_slice(&request.body).unwrap();
            let blocks = vec![
                upstream_tool_call(&messages, 0, "dup_call_1"),
                upstream_tool_call(&messages, 1, "dup_call_1"),
            ];
            let (status, body) = exchange_message(&request, &blocks, "tool_use").await;
            if stream {
                assert_eq!(status, reqwest::StatusCode::OK);
                let parsed = events(&body);
                assert_eq!(parsed.last().unwrap()["type"], "response.failed");
                assert!(
                    parsed.last().unwrap()["response"]["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("duplicate upstream tool call_id")
                );
                assert!(!parsed.iter().any(|ev| {
                    ev["type"] == "response.output_item.done"
                        || ev["type"] == "response.function_call_arguments.done"
                }));
            } else {
                assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
                let reply: Value = serde_json::from_slice(&body).unwrap();
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("duplicate upstream tool call_id")
                );
            }
        }
    }

    #[tokio::test]
    async fn defers_streaming_tool_completion_until_constraints_pass() {
        let mut request = tool_policy_request();
        request["stream"] = json!(true);
        request["parallel_tool_calls"] = json!(false);
        let request = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let messages: Value = serde_json::from_slice(&request.body).unwrap();
        // Tool A, then text, then forbidden second tool B
        let blocks = vec![
            upstream_tool_call(&messages, 0, "first_call"),
            json!({"type": "text", "text": "between tools"}),
            upstream_tool_call(&messages, 1, "second_call"),
        ];
        let (status, body) = exchange_message(&request, &blocks, "tool_use").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let parsed = events(&body);
        assert_eq!(parsed.last().unwrap()["type"], "response.failed");
        assert!(parsed.iter().any(|ev| ev["type"] == "response.output_text.delta"));
        assert!(!parsed.iter().any(|ev| {
            ev["type"] == "response.function_call_arguments.done"
                || (ev["type"] == "response.output_item.done"
                    && ev["item"]["type"] == "function_call")
        }));
    }

    #[test]
    fn responses_req_uses_configured_model_max_output_and_clamps_explicit_limit() {
        let omitted = json!({
            "model": "deepseek-v4.1-flash",
            "input": [{"role": "user", "content": "summarize"}],
        });
        let bridged = responses_req_to_anthropic_with_max_output(
            omitted.to_string().as_bytes(),
            |model| (model == "deepseek-v4.1-flash").then_some(131072),
        )
        .unwrap();
        let messages: Value = serde_json::from_slice(&bridged.body).unwrap();
        assert_eq!(messages["max_tokens"], 131072);

        let fallback = responses_req_to_anthropic_with_max_output(
            omitted.to_string().as_bytes(),
            |_| None,
        )
        .unwrap();
        let fallback_messages: Value = serde_json::from_slice(&fallback.body).unwrap();
        assert_eq!(fallback_messages["max_tokens"], 8192);

        let explicit_high = json!({
            "model": "deepseek-v4.1-flash",
            "max_output_tokens": 200000,
            "input": [{"role": "user", "content": "summarize"}],
        });
        let clamped = responses_req_to_anthropic_with_max_output(
            explicit_high.to_string().as_bytes(),
            |_| Some(131072),
        )
        .unwrap();
        let clamped_messages: Value = serde_json::from_slice(&clamped.body).unwrap();
        assert_eq!(clamped_messages["max_tokens"], 131072);

        let explicit_low = json!({
            "model": "deepseek-v4.1-flash",
            "max_output_tokens": 4096,
            "input": [{"role": "user", "content": "summarize"}],
        });
        let kept = responses_req_to_anthropic_with_max_output(
            explicit_low.to_string().as_bytes(),
            |_| Some(131072),
        )
        .unwrap();
        let kept_messages: Value = serde_json::from_slice(&kept.body).unwrap();
        assert_eq!(kept_messages["max_tokens"], 4096);
    }

    #[test]
    fn forked_codex_rollout_history_items_translate_cleanly_to_anthropic() {
        let req = json!({
            "model": "deepseek-v4.1-flash",
            "stream": true,
            "tools": [
                {
                    "type": "function",
                    "name": "shell_command",
                    "description": "Run shell command",
                    "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
                }
            ],
            "input": [
                {
                    "type": "additional_tools",
                    "id": "at_1",
                    "role": "developer",
                    "tools": [
                        {"type": "namespace", "name": "functions", "tools": [
                            {"type": "custom", "name": "exec", "format": {"type": "text"}}
                        ]}
                    ]
                },
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": "Base instructions"}]
                },
                {
                    "type": "compaction",
                    "id": "cmp_1",
                    "encrypted_content": "opaque-openai-blob"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Investigate issue"}]
                },
                {
                    "type": "reasoning",
                    "id": "rs_openai_1",
                    "summary": [],
                    "encrypted_content": "opaque-reasoning-blob"
                },
                {
                    "type": "custom_tool_call",
                    "id": "ctc_1",
                    "call_id": "call_exec_1",
                    "name": "exec",
                    "input": "ls -la"
                },
                {
                    "type": "custom_tool_call_output",
                    "id": "ctco_1",
                    "call_id": "call_exec_1",
                    "output": [{"type": "input_text", "text": "ok"}]
                },
                {
                    "type": "function_call_output",
                    "id": "fco_goal",
                    "name": "goal_objective",
                    "namespace": "agent",
                    "output": "Collect logs and report findings"
                },
                {
                    "type": "additional_tools",
                    "id": "at_2",
                    "role": "developer",
                    "tools": []
                },
                {
                    "type": "configuration_update",
                    "reasoning": {"effort": "medium"}
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Continue"}]
                }
            ]
        });

        let bridged = responses_req_to_anthropic(req.to_string().as_bytes()).unwrap();
        let body: Value = serde_json::from_slice(&bridged.body).unwrap();
        assert_eq!(body["system"], "Base instructions");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["id"], "call_exec_1");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "call_exec_1");
        let user_texts: Vec<&str> = msgs[2]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            .collect();
        assert!(
            user_texts
                .iter()
                .any(|t| t.contains("[agent.goal_objective]") && t.contains("Collect logs")),
            "expected synthetic function_call_output text to be preserved: {user_texts:?}"
        );
        assert!(user_texts.contains(&"Continue"));

        // Non-developer additional_tools must still be rejected.
        let mut bad = req;
        bad["input"][0]["role"] = json!("user");
        assert!(responses_req_to_anthropic(bad.to_string().as_bytes()).is_err());
    }

    #[tokio::test]
    async fn thinking_blocks_emit_summary_text_without_reasoning_content_array() {
        let request = json!({
            "model": "deepseek-v4.1-flash",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Hi"}]}
            ]
        });
        let translated = responses_req_to_anthropic(request.to_string().as_bytes()).unwrap();
        let body = [
            message_start(),
            event(
                "content_block_start",
                json!({"index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            ),
            event(
                "content_block_delta",
                json!({"index": 0, "delta": {"type": "thinking_delta", "thinking": "Inspecting "}}),
            ),
            event(
                "content_block_delta",
                json!({"index": 0, "delta": {"type": "thinking_delta", "thinking": "logs"}}),
            ),
            event(
                "content_block_delta",
                json!({"index": 0, "delta": {"type": "signature_delta", "signature": "sig_1"}}),
            ),
            event("content_block_stop", json!({"index": 0})),
            event(
                "content_block_start",
                json!({"index": 1, "content_block": {"type": "text", "text": ""}}),
            ),
            event(
                "content_block_delta",
                json!({"index": 1, "delta": {"type": "text_delta", "text": "Done."}}),
            ),
            event("content_block_stop", json!({"index": 1})),
            stop("end_turn"),
        ]
        .concat();

        let (head, raw) = exchange_with(&translated, &[body.as_bytes()], None).await;
        assert_eq!(head.as_u16(), 200);
        let sse_events = events(&raw);
        let names: Vec<&str> = sse_events
            .iter()
            .filter_map(|ev| ev["type"].as_str())
            .collect();
        assert!(names.contains(&"response.reasoning_summary_part.added"));
        assert!(names.contains(&"response.reasoning_summary_text.delta"));
        assert!(names.contains(&"response.reasoning_summary_text.done"));
        assert!(names.contains(&"response.reasoning_summary_part.done"));
        assert!(!names.contains(&"response.reasoning_text.delta"));
        assert!(!names.contains(&"response.reasoning_text.done"));

        let completed = sse_events.last().expect("completed event");
        assert_eq!(completed["type"], "response.completed");
        let reasoning = &completed["response"]["output"][0];
        assert_eq!(reasoning["type"], "reasoning");
        assert!(
            reasoning.get("content").is_none(),
            "reasoning item must omit content array so OpenAI /responses/compact accepts it: {reasoning}"
        );
        assert_eq!(
            reasoning["summary"],
            json!([{"type": "summary_text", "text": "Inspecting logs"}])
        );

        // Non-streaming JSON response must follow the same contract.
        let mut non_stream_req = request;
        non_stream_req["stream"] = json!(false);
        let ns_translated =
            responses_req_to_anthropic(non_stream_req.to_string().as_bytes()).unwrap();
        let ns_body = json!({
            "id": "msg_ns_think",
            "stop_reason": "end_turn",
            "content": [
                {"type": "thinking", "thinking": "Plan first"},
                {"type": "text", "text": "Ready."}
            ]
        })
        .to_string();
        let (ns_head, ns_raw) = exchange_with(&ns_translated, &[ns_body.as_bytes()], None).await;
        assert_eq!(ns_head.as_u16(), 200);
        let ns_json: Value = serde_json::from_slice(&ns_raw).unwrap();
        let ns_reasoning = &ns_json["output"][0];
        assert_eq!(ns_reasoning["type"], "reasoning");
        assert!(ns_reasoning.get("content").is_none());
        assert_eq!(
            ns_reasoning["summary"],
            json!([{"type": "summary_text", "text": "Plan first"}])
        );
    }
}
