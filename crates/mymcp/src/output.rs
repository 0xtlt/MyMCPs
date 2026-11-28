//! Output formatting and argument parsing for `mymcp`.

use mymcps_mcp::Tool;
use serde_json::{Map, Value};

/// Parse a `key=value` CLI argument, interpreting valid JSON literals
/// (`true`, `false`, `null`, numbers, arrays, objects) and falling back to a
/// string when the value is plain text.
pub fn parse_key_value_arg(raw: &str) -> Result<(String, Value), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --arg `{raw}`: expected KEY=VALUE"))?;
    if key.is_empty() {
        return Err(format!("invalid --arg `{raw}`: key cannot be empty"));
    }
    let parsed =
        serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.to_owned()));
    Ok((key.to_owned(), parsed))
}

/// Parse a `key=value` CLI argument strictly as a string.
pub fn parse_raw_key_value_arg(raw: &str) -> Result<(String, Value), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --raw-arg `{raw}`: expected KEY=VALUE"))?;
    if key.is_empty() {
        return Err(format!("invalid --raw-arg `{raw}`: key cannot be empty"));
    }
    Ok((key.to_owned(), Value::String(value.to_owned())))
}

/// Merge a JSON object input (if any) with `--arg` and `--raw-arg` pairs into
/// a tool arguments object.
pub fn build_tool_arguments(
    json_input: Option<&str>,
    args: &[String],
    raw_args: &[String],
) -> Result<Option<Map<String, Value>>, String> {
    let mut map = match json_input {
        Some(raw) if !raw.trim().is_empty() => {
            let value: Value = serde_json::from_str(raw)
                .map_err(|error| format!("invalid JSON tool arguments: {error}"))?;
            match value {
                Value::Object(object) => object,
                other => {
                    return Err(format!(
                        "tool arguments must be a JSON object, got {}",
                        value_kind(&other)
                    ));
                }
            }
        }
        _ => Map::new(),
    };

    for arg in args {
        let (key, value) = parse_key_value_arg(arg)?;
        map.insert(key, value);
    }
    for arg in raw_args {
        let (key, value) = parse_raw_key_value_arg(arg)?;
        map.insert(key, value);
    }

    if map.is_empty() && json_input.is_none() {
        Ok(None)
    } else {
        Ok(Some(map))
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Format the MCP catalog (`{ "mcps": [...] }`) for human/agent readability.
pub fn format_mcps_text(catalog: &Value) -> String {
    let Some(mcps) = catalog.get("mcps").and_then(Value::as_array) else {
        return serde_json::to_string_pretty(catalog).unwrap_or_default();
    };
    if mcps.is_empty() {
        return "No MCP servers available for this account/token.".to_owned();
    }

    let mut lines = Vec::with_capacity(mcps.len());
    for mcp in mcps {
        let slug = mcp.get("slug").and_then(Value::as_str).unwrap_or("-");
        let name = mcp.get("name").and_then(Value::as_str).unwrap_or("-");
        let status = mcp.get("status").and_then(Value::as_str).unwrap_or("-");
        let description = mcp
            .get("description")
            .and_then(Value::as_str)
            .map(single_line)
            .filter(|desc| !desc.is_empty());
        match description {
            Some(desc) => lines.push(format!("{slug}\t[{status}]\t{name} — {desc}")),
            None => lines.push(format!("{slug}\t[{status}]\t{name}")),
        }
    }
    lines.join("\n")
}

/// Format a list of tools for human/agent readability.
pub fn format_tools_text(tools: &[Tool]) -> String {
    if tools.is_empty() {
        return "No tools found.".to_owned();
    }
    let mut lines = Vec::with_capacity(tools.len());
    for tool in tools {
        let desc = tool
            .description()
            .map(single_line)
            .filter(|text| !text.is_empty());
        match desc {
            Some(desc) => lines.push(format!("{}\t{desc}", tool.name())),
            None => lines.push(tool.name().to_owned()),
        }
    }
    lines.join("\n")
}

/// Format a single tool inspection (name, description, JSON input schema).
pub fn format_tool_inspect_text(tool: &Tool) -> String {
    let mut out = String::new();
    out.push_str(tool.name());
    out.push('\n');
    if let Some(desc) = tool.description().filter(|text| !text.trim().is_empty()) {
        out.push('\n');
        out.push_str(desc.trim());
        out.push('\n');
    }
    out.push_str("\nInput schema:\n");
    out.push_str(
        &serde_json::to_string_pretty(tool.input_schema()).unwrap_or_else(|_| "{}".to_owned()),
    );
    out
}

/// Format a `tools/call` result for human/agent readability.
/// Returns `(text, is_error)`.
pub fn format_call_result_text(result: &Value) -> (String, bool) {
    let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    }
                }
                _ => {
                    if let Ok(pretty) = serde_json::to_string_pretty(block) {
                        parts.push(pretty);
                    }
                }
            }
        }
    }
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent")
        && let Ok(pretty) = serde_json::to_string_pretty(structured)
    {
        parts.push(pretty);
    }
    if parts.is_empty() {
        parts.push(serde_json::to_string_pretty(result).unwrap_or_default());
    }
    (parts.join("\n"), is_error)
}

fn single_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}
