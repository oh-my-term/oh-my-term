//! Convert upstream SSE deltas to Gemini chunks. Tool arguments are JSON
//! fragments, so only publish a function call when its arguments are complete.
use super::{LlmProtocol, array};
use crate::responses_bridge::SseDecoder;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::{io::AsyncWriteExt, net::TcpStream};

#[derive(Default)]
struct Call {
    name: String,
    id: String,
    args: String,
}

#[derive(Default)]
struct Stream {
    calls: BTreeMap<u64, Call>,
    usage: Value,
    input: u64,
    output: u64,
    limited: bool,
    emitted: bool,
}

impl Stream {
    fn delta(&mut self, event: &Value, anthropic: bool) -> Result<Option<Value>, String> {
        let mut parts = Vec::new();
        if anthropic {
            let index = event["index"].as_u64().unwrap_or_default();
            let block = &event["content_block"];
            let delta = &event["delta"];
            match event["type"].as_str() {
                Some("message_start") => {
                    self.usage = event["message"]["usage"].clone();
                    self.input = super::anthropic_prompt_tokens(&self.usage);
                }
                Some("content_block_start") if block["type"] == "tool_use" => {
                    let call = self.calls.entry(index).or_default();
                    call.id = block["id"].as_str().unwrap_or_default().into();
                    call.name = block["name"].as_str().unwrap_or_default().into();
                    if block["input"].as_object().is_some_and(|o| !o.is_empty()) {
                        call.args = block["input"].to_string();
                    }
                }
                Some("content_block_start")
                    if block["text"].as_str().is_some_and(|s| !s.is_empty()) =>
                {
                    parts.push(json!({"text":block["text"]}))
                }
                Some("content_block_delta") => match delta["type"].as_str() {
                    Some("text_delta") => parts.push(json!({"text":delta["text"]})),
                    Some("thinking_delta") => {
                        parts.push(json!({"text":delta["thinking"],"thought":true}))
                    }
                    Some("input_json_delta") => self
                        .calls
                        .entry(index)
                        .or_default()
                        .args
                        .push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                },
                Some("message_delta") => {
                    if let Some(fields) = event["usage"].as_object()
                        && let Some(usage) = self.usage.as_object_mut()
                    {
                        usage.extend(fields.clone());
                        self.input = super::anthropic_prompt_tokens(&self.usage);
                    }
                    self.output = event["usage"]["output_tokens"]
                        .as_u64()
                        .unwrap_or(self.output);
                    self.limited = delta["stop_reason"] == "max_tokens";
                }
                _ => {}
            }
        } else {
            let usage = &event["usage"];
            if usage.is_object() {
                self.usage = usage.clone();
            }
            self.input = usage["prompt_tokens"].as_u64().unwrap_or(self.input);
            self.output = usage["completion_tokens"].as_u64().unwrap_or(self.output);
            let choice = &event["choices"][0];
            let delta = &choice["delta"];
            self.limited |= choice["finish_reason"] == "length";
            for (field, thought) in [("reasoning_content", true), ("content", false)] {
                if let Some(t) = delta[field].as_str().filter(|s| !s.is_empty()) {
                    parts.push(json!({"text":t,"thought":thought}));
                }
            }
            for c in array(delta, "tool_calls") {
                let call = self
                    .calls
                    .entry(c["index"].as_u64().unwrap_or_default())
                    .or_default();
                if let Some(id) = c["id"].as_str() {
                    call.id = id.into();
                }
                let f = &c["function"];
                call.name.push_str(f["name"].as_str().unwrap_or_default());
                call.args
                    .push_str(f["arguments"].as_str().unwrap_or_default());
            }
        }
        if parts.is_empty() {
            return Ok(None);
        }
        self.emitted = true;
        Ok(Some(
            json!({"candidates":[{"content":{"role":"model","parts":parts}}]}),
        ))
    }

    fn finish(self) -> Result<Value, String> {
        let mut parts = Vec::new();
        for call in self.calls.into_values() {
            if call.name.is_empty() || self.limited {
                return Err("Incomplete upstream tool call".into());
            }
            let args = if call.args.is_empty() {
                json!({})
            } else {
                serde_json::from_str::<Value>(&call.args)
                    .map_err(|_| "Invalid upstream tool arguments")?
            };
            if !args.is_object() {
                return Err("Expected object tool arguments".into());
            }
            parts.push(json!({"functionCall":{"id":call.id,"name":call.name,"args":args}}));
        }
        if parts.is_empty() && !self.emitted {
            return Err("No upstream output".into());
        }
        Ok(
            json!({"candidates":[{"content":{"role":"model","parts":parts},"finishReason":if self.limited{"MAX_TOKENS"}else{"STOP"}}],
          "usageMetadata":{"promptTokenCount":self.input,"candidatesTokenCount":self.output,"totalTokenCount":self.input.saturating_add(self.output)}}),
        )
    }
}

async fn write(sock: &mut TcpStream, bytes: &[u8]) -> Result<(), String> {
    tokio::time::timeout(super::super::RESP_WRITE_TIMEOUT, sock.write_all(bytes))
        .await
        .map_err(|_| "Gemini write timed out")?
        .map_err(|e| e.to_string())
}

pub(super) async fn relay(
    sock: &mut TcpStream,
    mut resp: reqwest::Response,
    protocol: &LlmProtocol,
    usage: super::UsageSlot,
) -> Result<(), String> {
    let anthropic = *protocol == LlmProtocol::Anthropic;
    let mut decoder = SseDecoder::for_gemini_bridge();
    let mut state = Stream::default();
    let mut total = 0;
    write(
        sock,
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    )
    .await?;
    // Headers have already been sent. A closed stream alone loses the cause.
    let result = async {
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| "Provider stream interrupted".to_string())?
        {
            total += chunk.len();
            if total > super::super::MAX_REQ_BODY_BYTES {
                return Err("Upstream SSE exceeds size limit".into());
            }
            for fragment in chunk.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
                let Some(event) = decoder.push(fragment)? else {
                    continue;
                };
                if !event["error"].is_null() {
                    let error = super::provider_error(
                        super::upstream_status(&event),
                        "UPSTREAM_SSE",
                        &event,
                        resp.headers(),
                    );
                    return Ok(error);
                }
                let done = if anthropic {
                    event["type"] == "message_stop"
                } else {
                    event == "[DONE]"
                };
                if done {
                    let counts = state.usage.take();
                    let reply = state.finish()?;
                    usage.record(&counts, anthropic);
                    return Ok(reply);
                }
                if let Some(payload) = state.delta(&event, anthropic)? {
                    write(sock, format!("data: {payload}\n\n").as_bytes()).await?;
                }
            }
        }
        Err::<Value, String>("Incomplete provider stream".into())
    }
    .await;
    let final_event =
        result.unwrap_or_else(|reason| super::gemini_error(502, "STREAM_TRANSLATION", &reason));
    write(sock, format!("data: {final_event}\n\n").as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_stream_joins_prompt_and_completion_usage() {
        let mut stream = Stream::default();
        stream
            .delta(
                &json!({"type":"message_start","message":{"usage":{
                    "input_tokens":10,"cache_read_input_tokens":90,"output_tokens":1
                }}}),
                true,
            )
            .unwrap();
        stream
            .delta(
                &json!({"type":"message_delta","usage":{"output_tokens":20}}),
                true,
            )
            .unwrap();
        let slot = super::super::UsageSlot::default();
        slot.record(&stream.usage, true);
        assert_eq!(slot.snapshot()["used"], 120);
        stream.emitted = true;
        let end = stream.finish().unwrap();
        assert_eq!(end["usageMetadata"]["promptTokenCount"], 100);
        assert_eq!(end["usageMetadata"]["totalTokenCount"], 120);
    }

    #[test]
    fn gemini_stream_collects_tool_fragments_and_tracks_usage() {
        let mut stream = Stream::default();
        let start = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{"}}]}}]});
        let end = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]}}],"usage":{"prompt_tokens":5,"completion_tokens":2}});
        assert!(stream.delta(&start, false).unwrap().is_none());
        assert!(stream.delta(&end, false).unwrap().is_none());
        assert_eq!(stream.usage["prompt_tokens"], 5);
        let reply = stream.finish().unwrap();
        assert_eq!(reply["usageMetadata"]["totalTokenCount"], 7);
        assert_eq!(
            reply["candidates"][0]["content"]["parts"][0]["functionCall"],
            json!({"id":"a","name":"read","args":{}})
        );
        let mut stream = Stream::default();
        stream.delta(&json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"b","name":"read"}}),true).unwrap();
        stream.delta(&json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{"}}),true).unwrap();
        assert!(stream.finish().is_err());
    }
}
