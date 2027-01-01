//! Translates Anthropic Messages responses and SSE events into Responses format.

use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use super::request::{
    BridgeRequest, OutputFormat, ToolInput, ToolName, ToolPolicy, nonempty, object_argument, string,
};

const MAX_OUTPUT_BLOCKS: usize = 1024;

fn custom_input(text: &str) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct InputEnvelope {
        input: String,
    }
    serde_json::from_str::<InputEnvelope>(text)
        .map(|object| object.input)
        .map_err(|_| "upstream custom tool input must contain only an input string".into())
}

enum Finish<'a> {
    Completed,
    Incomplete(&'a str),
    Failed(&'a str),
}

impl Finish<'_> {
    fn from_stop_reason(reason: &str) -> Result<Finish<'static>, String> {
        match reason {
            "end_turn" | "stop_sequence" | "tool_use" => Ok(Finish::Completed),
            "max_tokens" | "model_context_window_exceeded" => {
                Ok(Finish::Incomplete("max_output_tokens"))
            }
            "refusal" => Ok(Finish::Incomplete("content_filter")),
            _ => Err(format!("unsupported upstream stop_reason: {reason}")),
        }
    }

    fn status(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Incomplete(_) => "incomplete",
            Self::Failed(_) => "failed",
        }
    }
}

#[derive(Default)]
struct Usage {
    uncached: u64,
    cache_created: u64,
    cache_read: u64,
    output: u64,
    present: bool,
}

impl Usage {
    fn update(&mut self, usage: &Value) -> Result<(), String> {
        if usage.is_null() {
            return Ok(());
        }
        if !usage.is_object() {
            return Err("upstream usage must be an object".into());
        }
        self.present = true;
        for (name, target) in [
            ("input_tokens", &mut self.uncached),
            ("cache_creation_input_tokens", &mut self.cache_created),
            ("cache_read_input_tokens", &mut self.cache_read),
            ("output_tokens", &mut self.output),
        ] {
            if let Some(tokens) = usage.get(name).filter(|value| !value.is_null()) {
                *target = tokens
                    .as_u64()
                    .ok_or_else(|| format!("invalid upstream usage: {name}"))?;
            }
        }
        Ok(())
    }

    fn json(&self) -> Value {
        if !self.present {
            return Value::Null;
        }
        let input = self
            .uncached
            .saturating_add(self.cache_created)
            .saturating_add(self.cache_read);
        json!({
            "input_tokens": input,
            "input_tokens_details": {"cached_tokens": self.cache_read},
            "output_tokens": self.output,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": input.saturating_add(self.output),
        })
    }
}

pub(super) struct Reply<'a> {
    id: String,
    model: String,
    created_at: u64,
    output: Vec<Value>,
    usage: Usage,
    block: Option<Block>,
    format: &'a OutputFormat,
    tools: &'a ToolPolicy,
    has_tool_call: bool,
    seen_call_ids: HashSet<String>,
    pending_call_completions: Vec<Event>,
}

impl<'a> Reply<'a> {
    pub(super) fn new(req: &'a BridgeRequest) -> Self {
        Self {
            id: "resp_omt".into(),
            model: req.model.clone(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            output: Vec::new(),
            usage: Usage::default(),
            block: None,
            format: &req.format,
            tools: &req.tools,
            has_tool_call: false,
            seen_call_ids: HashSet::new(),
            pending_call_completions: Vec::new(),
        }
    }

    fn read_header(&mut self, message: &Value) -> Result<(), String> {
        self.id = format!("resp_{}", nonempty(message, "id")?);
        if let Some(model) = message["model"].as_str().filter(|model| !model.is_empty()) {
            self.model = model.into();
        }
        self.usage.update(&message["usage"])
    }

    fn json(&self, finish: Option<Finish<'_>>) -> Value {
        let (status, error, incomplete) = match finish.as_ref() {
            Some(Finish::Failed(message)) => (
                "failed",
                json!({"code": "server_error", "message": message}),
                Value::Null,
            ),
            Some(Finish::Incomplete(reason)) => {
                ("incomplete", Value::Null, json!({"reason": reason}))
            }
            Some(Finish::Completed) => ("completed", Value::Null, Value::Null),
            None => ("in_progress", Value::Null, Value::Null),
        };
        json!({
            "id": self.id,
            "object": "response",
            "created_at": self.created_at,
            "status": status,
            "error": error,
            "incomplete_details": incomplete,
            "model": self.model,
            "output": self.output,
            "usage": finish.map(|_| self.usage.json()),
        })
    }
}

enum BlockKind {
    Text,
    Thinking,
    Call {
        call_id: String,
        name: ToolName,
        input: String,
    },
}

struct Block {
    id: String,
    index: usize,
    kind: BlockKind,
    value: String,
    stopped: bool,
}

impl Block {
    fn new(
        id: &str,
        index: usize,
        block: &Value,
        tools: &ToolPolicy,
        already_called: bool,
    ) -> Result<Self, String> {
        let (prefix, kind, value) = match string(block, "type")? {
            "text" => ("msg", BlockKind::Text, string(block, "text")?.to_string()),
            "thinking" => (
                "rs",
                BlockKind::Thinking,
                string(block, "thinking")?.to_string(),
            ),
            "tool_use" if block["input"].is_object() => {
                let name = tools.resolve_call(nonempty(block, "name")?, already_called)?;
                (
                    if name.input == ToolInput::Text {
                        "ctc"
                    } else {
                        "fc"
                    },
                    BlockKind::Call {
                        call_id: nonempty(block, "id")?.to_string(),
                        name,
                        input: block["input"].to_string(),
                    },
                    String::new(),
                )
            }
            kind => {
                return Err(format!(
                    "unsupported or malformed upstream content block: {kind}"
                ));
            }
        };
        Ok(Self {
            id: format!("{prefix}_{id}_{index}"),
            index,
            kind,
            value,
            stopped: false,
        })
    }

    fn text_part(&self, value: &str) -> Value {
        json!({"type": "output_text", "text": value, "annotations": [], "logprobs": []})
    }

    fn summary_part(&self, value: &str) -> Value {
        json!({"type": "summary_text", "text": value})
    }

    fn item(&self, status: &str) -> Value {
        let in_progress = status == "in_progress";
        let mut item = match &self.kind {
            BlockKind::Text => {
                let content = if in_progress {
                    vec![]
                } else {
                    vec![self.text_part(&self.value)]
                };
                json!({"type": "message", "role": "assistant", "content": content})
            }
            BlockKind::Thinking => {
                // OpenAI Responses API (/responses and /responses/compact) enforces
                // maxItems: 0 on `reasoning.content`; emitting `reasoning_text` breaks
                // OpenAI compaction if a Codex thread switches back to the default
                // provider. Emit standard `summary_text` under `summary` instead.
                let summary = if in_progress || self.value.is_empty() {
                    vec![]
                } else {
                    vec![self.summary_part(&self.value)]
                };
                json!({"type": "reasoning", "summary": summary})
            }
            BlockKind::Call { call_id, name, .. } => {
                let (kind, field) = match name.input {
                    ToolInput::Json => ("function_call", "arguments"),
                    ToolInput::Text => ("custom_tool_call", "input"),
                };
                let mut item = json!({
                    "type": kind,
                    "call_id": call_id,
                    "name": name.name,
                    (field): if in_progress { "" } else { &self.value },
                });
                if let Some(namespace) = &name.namespace {
                    item["namespace"] = json!(namespace);
                }
                item
            }
        };
        item["id"] = json!(self.id);
        item["status"] = json!(status);
        item
    }

    fn item_fields(&self, status: &str) -> Value {
        json!({"output_index": self.index, "item": self.item(status)})
    }

    fn content_fields(&self) -> Value {
        json!({"output_index": self.index, "item_id": self.id, "content_index": 0})
    }

    fn summary_fields(&self) -> Value {
        json!({"output_index": self.index, "item_id": self.id, "summary_index": 0})
    }

    fn delta(&self, text: &str) -> (&'static str, Value) {
        if matches!(self.kind, BlockKind::Thinking) {
            let mut fields = self.summary_fields();
            fields["delta"] = json!(text);
            return ("response.reasoning_summary_text.delta", fields);
        }
        let mut fields = self.content_fields();
        fields["delta"] = json!(text);
        let event = match self.kind {
            BlockKind::Text => {
                fields["logprobs"] = json!([]);
                "response.output_text.delta"
            }
            BlockKind::Thinking => unreachable!(),
            BlockKind::Call { ref name, .. } => {
                fields.as_object_mut().unwrap().remove("content_index");
                match name.input {
                    ToolInput::Json => "response.function_call_arguments.delta",
                    ToolInput::Text => "response.custom_tool_call_input.delta",
                }
            }
        };
        (event, fields)
    }

    fn custom_call(&self) -> bool {
        matches!(&self.kind, BlockKind::Call { name, .. } if name.input == ToolInput::Text)
    }

    fn finish_call_input(&mut self, complete: bool) -> Result<(), String> {
        let BlockKind::Call { input, name, .. } = &self.kind else {
            return Ok(());
        };
        if self.value.is_empty() {
            self.value.clone_from(input);
        }
        match name.input {
            ToolInput::Json if complete => {
                object_argument(&self.value)?;
            }
            ToolInput::Json => {}
            ToolInput::Text => {
                self.value = match custom_input(&self.value) {
                    Ok(input) => input,
                    Err(err) if complete => return Err(err),
                    Err(_) => String::new(),
                };
            }
        }
        Ok(())
    }

    fn upstream_delta<'a>(&self, delta: &'a Value) -> Result<Option<&'a str>, String> {
        let key = match (&self.kind, string(delta, "type")?) {
            (BlockKind::Text, "text_delta") => "text",
            (BlockKind::Thinking, "thinking_delta") => "thinking",
            (BlockKind::Thinking, "signature_delta") => return Ok(None),
            (BlockKind::Call { input, .. }, "input_json_delta") if input == "{}" => "partial_json",
            _ => return Err("upstream delta does not match its content block".into()),
        };
        Ok(Some(string(delta, key)?))
    }
}

pub(super) type Event = (&'static str, Value);

impl Reply<'_> {
    fn new_block(&mut self, index: usize, value: &Value) -> Result<Block, String> {
        let block = Block::new(&self.id, index, value, self.tools, self.has_tool_call)?;
        if let BlockKind::Call { ref call_id, .. } = block.kind {
            if !self.seen_call_ids.insert(call_id.clone()) {
                return Err(format!("duplicate upstream tool call_id: {call_id}"));
            }
            self.has_tool_call = true;
        }
        Ok(block)
    }

    fn start(&mut self, event: &Value, events: &mut Vec<Event>) -> Result<(), String> {
        let message = &event["message"];
        if !message["content"].is_null() && message["content"] != json!([]) {
            return Err("upstream message_start contains unexpected content".into());
        }
        self.read_header(message)?;
        let response = self.json(None);
        events.push(("response.created", json!({"response": response})));
        events.push(("response.in_progress", json!({"response": response})));
        Ok(())
    }

    fn begin_block(&mut self, event: &Value, events: &mut Vec<Event>) -> Result<(), String> {
        if self.block.as_ref().is_some_and(|block| !block.stopped) {
            return Err("upstream began a content block before ending the previous one".into());
        }
        let index = self.output.len() + usize::from(self.block.is_some());
        if index >= MAX_OUTPUT_BLOCKS || event["index"].as_u64() != Some(index as u64) {
            return Err("unexpected upstream content block index".into());
        }
        let block = self.new_block(index, &event["content_block"])?;
        self.finish_block("completed", events, true)?;
        events.push((
            "response.output_item.added",
            block.item_fields("in_progress"),
        ));
        if matches!(block.kind, BlockKind::Text) {
            let mut fields = block.content_fields();
            fields["part"] = block.text_part("");
            events.push(("response.content_part.added", fields));
        } else if matches!(block.kind, BlockKind::Thinking) {
            let mut fields = block.summary_fields();
            fields["part"] = block.summary_part("");
            events.push(("response.reasoning_summary_part.added", fields));
        }
        if !self.format.uses_schema() && !block.value.is_empty() {
            events.push(block.delta(&block.value));
        }
        self.block = Some(block);
        Ok(())
    }

    fn update_block(
        &mut self,
        event: &Value,
        stopped: bool,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        let block = self
            .block
            .as_mut()
            .filter(|block| !block.stopped && event["index"].as_u64() == Some(block.index as u64))
            .ok_or("upstream event refers to an inactive content block")?;
        if stopped {
            block.stopped = true;
        } else if let Some(text) = block
            .upstream_delta(&event["delta"])?
            .filter(|text| !text.is_empty())
        {
            block.value.push_str(text);
            // Messages streams the JSON envelope, while Responses expects raw custom input.
            if !self.format.uses_schema() && !block.custom_call() {
                events.push(block.delta(text));
            }
        }
        Ok(())
    }

    fn update_usage(&mut self, event: &Value) -> Result<(), String> {
        if self.block.as_ref().is_some_and(|block| !block.stopped) {
            return Err("upstream message_delta arrived before content_block_stop".into());
        }
        self.usage.update(&event["usage"])
    }

    fn finish_block(
        &mut self,
        status: &str,
        events: &mut Vec<Event>,
        defer_call_completion: bool,
    ) -> Result<(), String> {
        let Some(block) = self.block.as_mut() else {
            return Ok(());
        };
        let is_call = matches!(&block.kind, BlockKind::Call { .. });
        let target: &mut Vec<Event> = if is_call && defer_call_completion {
            &mut self.pending_call_completions
        } else {
            events
        };
        let send_input_delta =
            self.format.uses_schema() || block.custom_call() || block.value.is_empty();
        block.finish_call_input(status == "completed")?;
        let mut fields = block.content_fields();
        if self.format.uses_schema() && !is_call && !block.value.is_empty() {
            target.push(block.delta(&block.value));
        }
        match &block.kind {
            BlockKind::Text => {
                fields["text"] = json!(block.value);
                fields["logprobs"] = json!([]);
                target.push(("response.output_text.done", fields));
                let mut fields = block.content_fields();
                fields["part"] = block.text_part(&block.value);
                target.push(("response.content_part.done", fields));
            }
            BlockKind::Thinking => {
                let mut fields = block.summary_fields();
                fields["text"] = json!(block.value);
                target.push(("response.reasoning_summary_text.done", fields));
                let mut part_fields = block.summary_fields();
                part_fields["part"] = block.summary_part(&block.value);
                target.push(("response.reasoning_summary_part.done", part_fields));
            }
            BlockKind::Call { name, .. } => {
                if status == "completed" {
                    if send_input_delta && !block.value.is_empty() {
                        target.push(block.delta(&block.value));
                    }
                    fields.as_object_mut().unwrap().remove("content_index");
                    match name.input {
                        ToolInput::Json => {
                            fields["name"] = json!(name.name);
                            fields["arguments"] = json!(block.value);
                            target.push(("response.function_call_arguments.done", fields));
                        }
                        ToolInput::Text => {
                            fields["input"] = json!(block.value);
                            target.push(("response.custom_tool_call_input.done", fields));
                        }
                    }
                }
            }
        }
        if status == "completed" || !is_call {
            target.push(("response.output_item.done", block.item_fields(status)));
        }
        self.output.push(block.item(status));
        self.block = None;
        Ok(())
    }

    fn validate_completion(&self, reason: &str) -> Result<(), String> {
        if !self.has_tool_call && (self.tools.requires_call() || reason == "tool_use") {
            return Err("upstream Messages completed without a required tool call".into());
        }
        if !self.format.uses_schema() || reason == "tool_use" {
            return Ok(());
        }
        let mut text = String::new();
        for item in &self.output {
            if item["type"] == "message"
                && let Some(parts) = item["content"].as_array()
            {
                for part in parts {
                    if let Some(value) = part["text"].as_str() {
                        text.push_str(value);
                    }
                }
            }
        }
        self.format.validate_json(&text)
    }

    fn complete(
        &mut self,
        stop_reason: Option<&str>,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        if self.block.as_ref().is_some_and(|block| !block.stopped) {
            return Err("upstream message_stop arrived before content_block_stop".into());
        }
        let reason = stop_reason.ok_or("upstream message_stop omitted stop_reason")?;
        let finish = Finish::from_stop_reason(reason)?;
        let terminal = if matches!(finish, Finish::Completed) {
            self.finish_block(finish.status(), events, true)?;
            self.validate_completion(reason)?;
            events.append(&mut self.pending_call_completions);
            "response.completed"
        } else {
            self.pending_call_completions.clear();
            if self.format.uses_schema() {
                self.block = None;
                self.output.clear();
            } else {
                self.finish_block(finish.status(), events, false)?;
            }
            "response.incomplete"
        };
        events.push((terminal, json!({"response": self.json(Some(finish))})));
        Ok(())
    }

    fn abort(&mut self, error: &str) -> Event {
        self.pending_call_completions.clear();
        let active = self.block.take();
        if self.format.uses_schema() {
            self.output.clear();
        } else if let Some(mut block) = active {
            let _ = block.finish_call_input(false);
            self.output.push(block.item("incomplete"));
        }
        (
            "response.failed",
            json!({"response": self.json(Some(Finish::Failed(error)))}),
        )
    }

    pub(super) fn read_json(mut self, msg: &Value) -> Result<Value, String> {
        if msg["type"] == "error" {
            return Err(msg["error"]["message"]
                .as_str()
                .unwrap_or("upstream Messages error")
                .into());
        }
        self.read_header(msg)?;
        let reason = nonempty(msg, "stop_reason")?;
        let finish = Finish::from_stop_reason(reason)?;
        let blocks = msg["content"]
            .as_array()
            .ok_or("upstream Messages content must be an array")?;
        if blocks.len() > MAX_OUTPUT_BLOCKS {
            return Err("upstream Messages content exceeds block limit".into());
        }
        for (index, value) in blocks.iter().enumerate() {
            let mut block = self.new_block(index, value)?;
            let status = if index + 1 == blocks.len() {
                finish.status()
            } else {
                "completed"
            };
            block.finish_call_input(status == "completed")?;
            self.output.push(block.item(status));
        }
        if matches!(finish, Finish::Completed) {
            self.validate_completion(reason)?;
        } else if self.format.uses_schema() {
            self.output.clear();
        }
        Ok(self.json(Some(finish)))
    }
}

pub(super) struct StreamState<'a> {
    reply: Reply<'a>,
    started: bool,
    stop_reason: Option<String>,
    deferred: Option<Vec<Event>>,
}

impl<'a> StreamState<'a> {
    pub(super) fn new(req: &'a BridgeRequest) -> Self {
        Self {
            reply: Reply::new(req),
            started: false,
            stop_reason: None,
            deferred: req.format.uses_schema().then(Vec::new),
        }
    }

    pub(super) fn abort(&mut self, error: &str) -> Event {
        self.deferred = None;
        self.reply.abort(error)
    }

    pub(super) fn handle(&mut self, event: Value) -> Result<(Vec<Event>, bool), String> {
        let kind = string(&event, "type")?;
        let mut events = Vec::new();
        match kind {
            "error" => {
                return Err(event["error"]["message"]
                    .as_str()
                    .unwrap_or("upstream Messages error")
                    .into());
            }
            "ping" => {}
            "message_start" if !self.started => {
                self.reply.start(&event, &mut events)?;
                self.started = true;
            }
            "content_block_start" if self.started && self.stop_reason.is_none() => {
                self.reply.begin_block(&event, &mut events)?;
            }
            "content_block_delta" | "content_block_stop" => {
                self.reply
                    .update_block(&event, kind == "content_block_stop", &mut events)?;
            }
            "message_delta" if self.started => {
                self.reply.update_usage(&event)?;
                if !event["delta"]["stop_reason"].is_null() {
                    let reason = nonempty(&event["delta"], "stop_reason")?;
                    if self
                        .stop_reason
                        .as_deref()
                        .is_some_and(|prev| prev != reason)
                    {
                        return Err("upstream message_delta changed stop_reason".into());
                    }
                    self.stop_reason = Some(reason.into());
                }
            }
            "message_stop" if self.started => {
                self.reply
                    .complete(self.stop_reason.as_deref(), &mut events)?;
                if let Some(mut deferred) = self.deferred.take()
                    && events
                        .last()
                        .is_some_and(|event| event.0 == "response.completed")
                {
                    deferred.append(&mut events);
                    events = deferred;
                }
                return Ok((events, true));
            }
            "message_start" | "content_block_start" | "message_delta" | "message_stop" => {
                return Err(format!("unexpected upstream SSE event: {kind}"));
            }
            _ => {}
        }
        if kind != "message_start"
            && let Some(deferred) = self.deferred.as_mut()
        {
            deferred.append(&mut events);
        }
        Ok((events, false))
    }
}

