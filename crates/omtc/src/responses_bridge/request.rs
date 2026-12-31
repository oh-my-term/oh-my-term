//! Maps Responses request fields and tool definitions to Messages.

use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) fn string<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .ok_or_else(|| format!("{field} must be a string"))
}

pub(super) fn nonempty<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    let text = string(value, field)?;
    if text.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    Ok(text)
}

pub(super) fn object_argument(text: &str) -> Result<Value, String> {
    match serde_json::from_str(text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err("function arguments must be a JSON object".into()),
    }
}

fn image_block(part: &Value) -> Result<Value, String> {
    let url = nonempty(part, "image_url")?;
    let source = if let Some(data) = url.strip_prefix("data:") {
        let (mime, encoded) = data
            .split_once(";base64,")
            .ok_or("input_image data URL must use base64")?;
        if !matches!(
            mime,
            "image/jpeg" | "image/png" | "image/gif" | "image/webp"
        ) || encoded.is_empty()
        {
            return Err("input_image data URL must contain an Anthropic-supported image".into());
        }
        json!({"type": "base64", "media_type": mime, "data": encoded})
    } else {
        reqwest::Url::parse(url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .ok_or("input_image requires an HTTP(S) URL or base64 image data")?;
        json!({"type": "url", "url": url})
    };
    Ok(json!({"type": "image", "source": source}))
}

fn content_blocks(content: &Value, allow_image: bool) -> Result<Vec<Value>, String> {
    if let Some(text) = content.as_str() {
        return Ok(if text.is_empty() {
            Vec::new()
        } else {
            vec![json!({"type": "text", "text": text})]
        });
    }
    let parts = content
        .as_array()
        .ok_or("message content or function output must be a string or array")?;
    let mut blocks = Vec::with_capacity(parts.len());
    for part in parts {
        let kind = part["type"].as_str().unwrap_or_default();
        let text = match kind {
            "input_image" if allow_image => {
                blocks.push(image_block(part)?);
                continue;
            }
            "input_text" | "output_text" | "text" => string(part, "text")?,
            "refusal" => string(part, "refusal")?,
            "" if part.is_string() => part.as_str().unwrap_or_default(),
            _ => return Err(format!("unsupported Responses content type: {kind:?}")),
        };
        if !text.is_empty() {
            blocks.push(json!({"type": "text", "text": text}));
        }
    }
    Ok(blocks)
}

fn push_message(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut()
        && last["role"] == role
        && let Some(content) = last["content"].as_array_mut()
    {
        content.append(&mut blocks);
    } else {
        messages.push(json!({"role": role, "content": blocks}));
    }
}

fn request_messages(
    req: &Value,
    routes: &ToolRoutes,
    has_declaration: bool,
    structured: bool,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let mut system = Vec::new();
    if !req["instructions"].is_null() {
        system.extend(content_blocks(&req["instructions"], false)?);
    }

    let mut messages = Vec::new();
    if let Some(text) = req["input"].as_str() {
        push_message(&mut messages, "user", content_blocks(&json!(text), false)?);
        return Ok((system, messages));
    }

    let items = req["input"]
        .as_array()
        .ok_or("input must be a string or array")?;
    // History uses the same aliases and collision checks as current tools.
    // Its additional names are only for translating the request.
    let mut history_routes = Cow::Borrowed(routes);
    for item in items.iter().skip(usize::from(has_declaration)) {
        match item["type"].as_str() {
            Some(kind @ ("function_call" | "custom_tool_call")) => {
                let (input_kind, args) = if kind == "custom_tool_call" {
                    (ToolInput::Text, json!({"input": string(item, "input")?}))
                } else {
                    let args = match &item["arguments"] {
                        args @ Value::Object(_) => args.clone(),
                        args => object_argument(args.as_str().unwrap_or_default())?,
                    };
                    (ToolInput::Json, args)
                };
                push_message(
                    &mut messages,
                    "assistant",
                    vec![json!({
                        "type": "tool_use",
                        "id": nonempty(item, "call_id")?,
                        "name": history_routes.to_mut().register(item, namespace(item)?, input_kind)?,
                        "input": args,
                    })],
                );
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let output = &item["output"];
                let synthetic_name = if item["call_id"].is_null() {
                    item["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };
                if let Some(name) = synthetic_name {
                    // Synthetic Responses outputs without a `call_id` but with an
                    // explicit `name` (e.g. Codex `agent.goal_objective` items
                    // persisted in rollouts) cannot be sent as Anthropic
                    // `tool_result` blocks; preserve their content as a user
                    // context message instead of failing the turn.
                    let mut blocks = if output.is_null() {
                        Vec::new()
                    } else {
                        content_blocks(output, true)?
                    };
                    if !blocks.is_empty() {
                        let label = match item["namespace"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(ns) => format!("[{ns}.{name}]"),
                            None => format!("[{name}]"),
                        };
                        if let Some(first_text) = blocks
                            .first_mut()
                            .filter(|b| b["type"] == "text")
                            .and_then(|b| b["text"].as_str().map(str::to_owned))
                        {
                            blocks[0]["text"] = json!(format!("{label}\n{first_text}"));
                        } else {
                            blocks.insert(0, json!({"type": "text", "text": label}));
                        }
                        push_message(&mut messages, "user", blocks);
                    }
                } else {
                    let content = if output.is_string() {
                        output.clone()
                    } else {
                        json!(content_blocks(output, true)?)
                    };
                    push_message(
                        &mut messages,
                        "user",
                        vec![json!({
                            "type": "tool_result",
                            "tool_use_id": nonempty(item, "call_id")?,
                            "content": content,
                        })],
                    );
                }
            }
            Some("additional_tools") => {
                if !structured && item["role"] == "developer" {
                    // Historical developer tool declaration from an earlier OpenAI
                    // Responses turn (e.g. a Codex rollout forked onto an Anthropic
                    // provider). Active tools for this turn come from `req["tools"]`.
                } else {
                    return Err("additional_tools requires a leading developer declaration before a structured request without history".into());
                }
            }
            Some("compaction") => {
                // Opaque OpenAI-encrypted compaction summaries cannot be decrypted
                // by Anthropic upstreams; preserve plain-text summary if present,
                // otherwise skip cleanly.
                if let Some(summary) = item["summary"].as_str().filter(|s| !s.trim().is_empty()) {
                    push_message(
                        &mut messages,
                        "assistant",
                        vec![json!({"type": "text", "text": summary})],
                    );
                }
            }
            Some("reasoning" | "configuration_update") => {
                // OpenAI reasoning items (including `encrypted_content` blobs from
                // prior OpenAI turns) and mid-rollout configuration_update markers
                // cannot be replayed to Anthropic upstreams.
            }
            Some("message") | None => match nonempty(item, "role")? {
                "system" | "developer" => system.extend(content_blocks(&item["content"], false)?),
                "assistant" => push_message(
                    &mut messages,
                    "assistant",
                    content_blocks(&item["content"], false)?,
                ),
                "user" => push_message(
                    &mut messages,
                    "user",
                    content_blocks(&item["content"], true)?,
                ),
                role => return Err(format!("unsupported Responses role: {role}")),
            },
            Some(kind) => return Err(format!("unsupported Responses input item: {kind}")),
        }
    }
    for message in &mut messages {
        if message["role"] == "user"
            && let Some(content) = message["content"].as_array_mut()
        {
            content.sort_by_key(|block| block["type"] != "tool_result");
        }
    }
    Ok((system, messages))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ToolInput {
    Json,
    Text,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct ToolName {
    pub(super) name: String,
    pub(super) namespace: Option<String>,
    pub(super) input: ToolInput,
}

fn namespace(item: &Value) -> Result<Option<&str>, String> {
    if item["namespace"].is_null() {
        return Ok(None);
    }
    nonempty(item, "namespace").map(Some)
}

#[derive(Clone, Default)]
pub(super) struct ToolRoutes(HashMap<String, ToolName>);

impl ToolRoutes {
    pub(super) fn resolve(&self, alias: &str) -> Option<ToolName> {
        self.0.get(alias).cloned()
    }

    fn register(
        &mut self,
        item: &Value,
        namespace: Option<&str>,
        input: ToolInput,
    ) -> Result<String, String> {
        let name = nonempty(item, "name")?;
        let valid = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        if !name.bytes().all(valid) || namespace.is_some_and(|ns| !ns.bytes().all(valid)) {
            return Err(
                "tool names and namespaces must use letters, digits, underscores or hyphens".into(),
            );
        }
        let target = ToolName {
            name: name.into(),
            namespace: namespace.map(str::to_owned),
            input,
        };
        let alias = if let Some(ns) = namespace {
            let mut hasher = DefaultHasher::new();
            target.hash(&mut hasher);
            let label = format!("{ns}__{name}");
            format!("{}_{:016x}", &label[..label.len().min(47)], hasher.finish())
        } else if name.len() <= 64 {
            name.to_string()
        } else {
            return Err("Anthropic tool names must have at most 64 characters".into());
        };
        match self.0.entry(alias.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(target);
            }
            Entry::Occupied(entry) if entry.get() != &target => {
                return Err("tool names collide after conversion to Anthropic".into());
            }
            Entry::Occupied(_) => {}
        }
        Ok(alias)
    }
}

fn map_function(tool: &Value, ns: Option<&str>, routes: &mut ToolRoutes) -> Result<Value, String> {
    let mut entry = json!({"name": routes.register(tool, ns, ToolInput::Json)?});
    if !tool["description"].is_null() {
        entry["description"] = json!(string(tool, "description")?);
    }
    entry["input_schema"] = match &tool["parameters"] {
        Value::Null => json!({"type": "object", "properties": {}}),
        schema @ Value::Object(_) => schema.clone(),
        _ => return Err("function parameters must be a JSON Schema object".into()),
    };
    if tool["strict"] == true {
        entry["strict"] = json!(true);
    }
    Ok(entry)
}

fn map_custom(tool: &Value, ns: Option<&str>, routes: &mut ToolRoutes) -> Result<Value, String> {
    let name = routes.register(tool, ns, ToolInput::Text)?;
    let mut description = match &tool["description"] {
        Value::Null => String::new(),
        _ => format!("{}\n\n", string(tool, "description")?),
    };
    description.push_str("Supply the tool's exact text as the only field `input`. Preserve whitespace and line breaks.");
    if let Some(format) = tool.get("format").filter(|format| !format.is_null()) {
        match string(format, "type")? {
            "text" => {}
            "grammar" => {
                let syntax = nonempty(format, "syntax")?;
                let definition = nonempty(format, "definition")?;
                description.push_str(&format!(
                    "\n\nThe input must follow this {syntax} grammar:\n{definition}"
                ));
            }
            format => return Err(format!("unsupported custom tool format: {format}")),
        }
    }
    Ok(json!({
        "name": name,
        "description": description,
        "input_schema": {
            "type": "object", "properties": {"input": {"type": "string"}},
            "required": ["input"], "additionalProperties": false,
        },
    }))
}

enum ToolChoice {
    Auto,
    None,
    Required,
    Specific(String),
}

pub(super) struct ToolPolicy {
    routes: ToolRoutes,
    choice: ToolChoice,
    allow_parallel: bool,
}

impl ToolPolicy {
    pub(super) fn resolve_call(
        &self,
        alias: &str,
        already_called: bool,
    ) -> Result<ToolName, String> {
        let name = self
            .routes
            .resolve(alias)
            .ok_or("upstream Messages returned an undeclared tool call")?;
        match &self.choice {
            ToolChoice::None => {
                return Err(
                    "upstream Messages returned a tool call when tools were forbidden".into(),
                );
            }
            ToolChoice::Specific(expected) if alias != expected => {
                return Err("upstream Messages called a different tool than requested".into());
            }
            _ => {}
        }
        if !self.allow_parallel && already_called {
            return Err("upstream Messages returned multiple tool calls when parallel tool calls were disabled".into());
        }
        Ok(name)
    }

    pub(super) fn requires_call(&self) -> bool {
        matches!(self.choice, ToolChoice::Required | ToolChoice::Specific(_))
    }
}

fn map_tools(
    req: &Value,
    out: &mut Value,
    declared: Option<&[Value]>,
) -> Result<ToolPolicy, String> {
    let mut routes = ToolRoutes::default();
    let tools = match &req["tools"] {
        Value::Null => &[][..],
        Value::Array(tools) => tools,
        _ => return Err("tools must be an array".into()),
    };
    let extra = declared.unwrap_or_default();
    let mut mapped = Vec::with_capacity(tools.len() + extra.len());
    for tool in tools.iter().chain(extra) {
        match string(tool, "type")? {
            "function" => mapped.push(map_function(tool, None, &mut routes)?),
            "custom" => mapped.push(map_custom(tool, None, &mut routes)?),
            "namespace" => {
                let ns = nonempty(tool, "name")?;
                let description = tool["description"]
                    .as_str()
                    .filter(|value| !value.is_empty());
                let children = tool["tools"]
                    .as_array()
                    .ok_or("namespace tools must be an array")?;
                for child in children {
                    let mut child = match string(child, "type")? {
                            "function" => map_function(child, Some(ns), &mut routes)?,
                            "custom" => map_custom(child, Some(ns), &mut routes)?,
                            _ => return Err("only function and custom tools can be mapped from a Responses namespace".into()),
                        };
                    if let Some(description) = description {
                        child["description"] = if let Some(detail) = child["description"].as_str() {
                            json!(format!("{description}\n\n{detail}"))
                        } else {
                            json!(description)
                        };
                    }
                    mapped.push(child);
                }
            }
            "web_search"
            | "web_search_preview"
            | "web_search_preview_2025_03_11"
            | "file_search"
            | "code_interpreter"
            | "image_generation"
            | "computer"
            | "computer_use_preview"
            | "mcp"
            | "tool_search" => {}
            kind => return Err(format!("unsupported Responses tool type: {kind}")),
        }
    }
    let mut aliases = HashSet::new();
    for tool in &mapped {
        let name = nonempty(tool, "name")?;
        if !aliases.insert(name) {
            return Err("duplicate tool name after conversion to Anthropic".into());
        }
    }
    let choice = &req["tool_choice"];
    let choice = match choice.as_str() {
        None if choice.is_null() => ToolChoice::Auto,
        Some("auto") => ToolChoice::Auto,
        Some("none") => ToolChoice::None,
        Some("required") if !mapped.is_empty() => ToolChoice::Required,
        Some("required") => return Err("tool_choice requires an Anthropic-compatible tool".into()),
        None if choice.is_object()
            && matches!(choice["type"].as_str(), Some("function" | "custom")) =>
        {
            let input = if choice["type"] == "custom" {
                ToolInput::Text
            } else {
                ToolInput::Json
            };
            let alias = routes.register(choice, namespace(choice)?, input)?;
            if !aliases.contains(alias.as_str()) {
                return Err("tool_choice refers to a missing tool".into());
            }
            ToolChoice::Specific(alias)
        }
        _ => return Err("unsupported Responses tool_choice".into()),
    };
    let allow_parallel = match req["parallel_tool_calls"] {
        Value::Null => true,
        Value::Bool(enabled) => enabled,
        _ => return Err("parallel_tool_calls must be a boolean".into()),
    };
    // The developer declaration for structured replies documents tools without authorizing a call.
    // Enforce the same choice on both the upstream Messages request and downstream response checks.
    let choice = if declared.is_some() {
        ToolChoice::None
    } else {
        choice
    };
    if !mapped.is_empty() {
        out["tools"] = json!(mapped);
        let mut selection = match &choice {
            ToolChoice::Auto => json!({"type": "auto"}),
            ToolChoice::None => json!({"type": "none"}),
            ToolChoice::Required => json!({"type": "any"}),
            ToolChoice::Specific(alias) => json!({"type": "tool", "name": alias}),
        };
        if !allow_parallel && !matches!(choice, ToolChoice::None) {
            selection["disable_parallel_tool_use"] = json!(true);
        }
        if !matches!(choice, ToolChoice::Auto) || !allow_parallel {
            out["tool_choice"] = selection;
        }
    }
    Ok(ToolPolicy {
        routes,
        choice,
        allow_parallel,
    })
}

fn developer_tools(req: &Value, structured: bool) -> Result<Option<&[Value]>, String> {
    let Some(items) = req["input"].as_array() else {
        return Ok(None);
    };
    let Some(first) = items
        .first()
        .filter(|item| item["type"] == "additional_tools")
    else {
        return Ok(None);
    };
    if !structured {
        // Non-structured conversation/compaction requests may carry historical
        // developer `additional_tools` items from a prior OpenAI Codex rollout;
        // `request_messages` validates and skips them while `req["tools"]` carries
        // the current turn's active tools.
        return Ok(None);
    }
    if first["role"] != "developer"
        || !items[1..].iter().all(|item| {
            matches!(item["type"].as_str(), Some("reasoning"))
                || ((item["type"].is_null() || item["type"] == "message")
                    && matches!(
                        item["role"].as_str(),
                        Some("developer" | "system" | "user" | "assistant")
                    ))
        })
    {
        return Err("additional_tools requires a leading developer declaration before a structured request without history".into());
    }
    if first.as_object().is_some_and(|fields| {
        fields
            .keys()
            .any(|key| !matches!(key.as_str(), "type" | "role" | "id" | "tools"))
    }) {
        return Err("unsupported field in developer additional_tools".into());
    }
    if !req["tool_choice"].is_null()
        && !matches!(req["tool_choice"].as_str(), Some("auto" | "none"))
    {
        return Err("a structured developer declaration cannot require a tool call".into());
    }
    let tools = first["tools"]
        .as_array()
        .ok_or("additional_tools.tools must be an array")?;
    for tool in tools {
        if tool["type"] == "namespace" {
            if tool.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .any(|key| !matches!(key.as_str(), "type" | "name" | "description" | "tools"))
            }) {
                return Err("unsupported field in a developer tool namespace".into());
            }
            let children = tool["tools"]
                .as_array()
                .ok_or("tool namespace tools must be an array")?;
            for child in children {
                check_developer_tool(child)?;
            }
        } else {
            check_developer_tool(tool)?;
        }
    }
    Ok(Some(tools))
}

fn check_developer_tool(tool: &Value) -> Result<(), String> {
    let allowed: &[&str] = match string(tool, "type")? {
        "function" => &["type", "name", "description", "parameters", "strict"],
        "custom" => &["type", "name", "description", "format"],
        _ => return Err("unsupported tool in developer additional_tools".into()),
    };
    if tool
        .as_object()
        .is_some_and(|fields| fields.keys().any(|key| !allowed.contains(&key.as_str())))
    {
        return Err("unsupported field in a developer additional tool".into());
    }
    Ok(())
}

fn map_output_format(text: &Value, out: &mut Value) -> Result<OutputFormat, String> {
    if text.is_null() {
        return Ok(OutputFormat::Text);
    }
    let settings = text.as_object().ok_or("text must be an object")?;
    if let Some(key) = settings
        .keys()
        .find(|key| !matches!(key.as_str(), "format" | "verbosity"))
    {
        return Err(format!("unsupported text setting: {key}"));
    }
    let format = &text["format"];
    if format.is_null() {
        return Ok(OutputFormat::Text);
    }
    let kind = string(format, "type")?;
    let fields = format.as_object().ok_or("text.format must be an object")?;
    if kind == "text" {
        if fields.len() != 1 {
            return Err("plain text format accepts only the type field".into());
        }
        return Ok(OutputFormat::Text);
    }
    if kind != "json_schema" {
        return Err(format!("unsupported Responses text format: {kind}"));
    }
    if let Some(key) = fields.keys().find(|key| {
        !matches!(
            key.as_str(),
            "type" | "schema" | "name" | "description" | "strict"
        )
    }) {
        return Err(format!("unsupported JSON schema format setting: {key}"));
    }
    if let Some(name) = fields.get("name") {
        let name = name.as_str().ok_or("text.format.name must be a string")?;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err("invalid text.format.name".into());
        }
    }
    if fields
        .get("description")
        .is_some_and(|value| !value.is_string())
    {
        return Err("text.format.description must be a string".into());
    }
    if fields
        .get("strict")
        .is_some_and(|value| !value.is_boolean() && !value.is_null())
    {
        return Err("text.format.strict must be a boolean or null".into());
    }
    // Verbosity is a Responses presentation hint; Messages enforces the same schema without it.
    if !text["verbosity"].is_null()
        && !matches!(text["verbosity"].as_str(), Some("low" | "medium" | "high"))
    {
        return Err("text.verbosity must be low, medium, high, or null".into());
    }
    let schema = &format["schema"];
    if !schema.is_object() {
        return Err("text.format.schema must be a JSON Schema object".into());
    }
    let options = jsonschema::options()
        .offline()
        .should_validate_formats(true)
        .should_ignore_unknown_formats(false);
    let options = if schema.get("$schema").is_none() {
        options.with_draft(jsonschema::Draft::Draft202012)
    } else {
        options
    };
    let validator = options.build(schema).map_err(
        |_| "text.format.schema must be a valid JSON Schema with no external references",
    )?;
    out["output_config"] = json!({"format": {"type": "json_schema", "schema": schema}});
    Ok(OutputFormat::Schema {
        validator: (format["strict"] == true).then(|| Box::new(validator)),
    })
}

pub(super) enum OutputFormat {
    Text,
    Schema {
        validator: Option<Box<jsonschema::Validator>>,
    },
}

impl OutputFormat {
    pub(super) fn uses_schema(&self) -> bool {
        matches!(self, Self::Schema { .. })
    }

    pub(super) fn validate_json(&self, text: &str) -> Result<(), String> {
        let output = serde_json::from_str::<Value>(text)
            .map_err(|_| "upstream Messages did not return complete structured JSON")?;
        if let Self::Schema {
            validator: Some(validator),
            ..
        } = self
            && !validator.is_valid(&output)
        {
            return Err("upstream Messages JSON did not match the requested schema".into());
        }
        Ok(())
    }
}

pub(crate) struct BridgeRequest {
    pub(crate) body: Vec<u8>,
    pub(super) stream: bool,
    pub(super) format: OutputFormat,
    pub(super) model: String,
    pub(super) tools: ToolPolicy,
}

#[cfg(test)]
pub(crate) fn responses_req_to_anthropic(body: &[u8]) -> Result<BridgeRequest, String> {
    responses_req_to_anthropic_with_max_output(body, |_| None)
}

pub(crate) fn responses_req_to_anthropic_with_max_output(
    body: &[u8],
    lookup_max_output: impl FnOnce(&str) -> Option<u64>,
) -> Result<BridgeRequest, String> {
    let req: Value =
        serde_json::from_slice(body).map_err(|err| format!("invalid Responses JSON: {err}"))?;
    let model = nonempty(&req, "model")?;
    let stream = match req["stream"] {
        Value::Null => false,
        Value::Bool(stream) => stream,
        _ => return Err("stream must be a boolean".into()),
    };
    let configured_max_output = lookup_max_output(model).filter(|&n| n > 0);
    let max_tokens = match req
        .get("max_output_tokens")
        .or_else(|| req.get("max_tokens"))
    {
        Some(value) if !value.is_null() => {
            let requested = value
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("max_output_tokens must be a positive integer")?;
            configured_max_output.map_or(requested, |limit| requested.min(limit))
        }
        _ => configured_max_output.unwrap_or(8192),
    };
    for name in ["previous_response_id", "conversation"] {
        if !req[name].is_null() {
            return Err(format!(
                "{name} is unsupported; send the full input history"
            ));
        }
    }
    if req["background"] == true {
        return Err("background Responses requests are unsupported".into());
    }
    let mut out = json!({
        "model": model,
        "max_tokens": max_tokens,
        "stream": stream,
    });
    let format = map_output_format(&req["text"], &mut out)?;
    let declared = developer_tools(&req, format.uses_schema())?;
    let tools = map_tools(&req, &mut out, declared)?;
    let (system, messages) = request_messages(
        &req,
        &tools.routes,
        declared.is_some(),
        format.uses_schema(),
    )?;
    if messages.is_empty() {
        return Err("input must contain a non-empty message".into());
    }
    out["messages"] = json!(messages);
    if !system.is_empty() {
        let text = system.iter().filter_map(|part| part["text"].as_str());
        out["system"] = json!(text.collect::<Vec<_>>().join("\n\n"));
    }
    for field in ["temperature", "top_p"] {
        if !req[field].is_null() {
            out[field] = json!(
                req[field]
                    .as_f64()
                    .ok_or_else(|| format!("{field} must be numeric"))?
            );
        }
    }
    let body =
        serde_json::to_vec(&out).map_err(|err| format!("serialize Messages request: {err}"))?;
    Ok(BridgeRequest {
        body,
        stream,
        format,
        model: model.to_string(),
        tools,
    })
}
