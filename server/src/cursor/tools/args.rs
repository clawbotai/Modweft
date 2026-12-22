//! Shared Cursor tool names, arguments and validation errors.
use crate::{cursor::protocol::proto::agent::v1 as pb, model::ToolCall, Error, Result};
use serde_json::Value;
pub(super) fn optional(call: &ToolCall, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| call.arguments.get(name)?.as_str())
        .map(str::to_owned)
}
pub(super) fn string(call: &ToolCall, name: &str) -> Result<String> {
    string_any(call, &[name])
}
pub(super) fn string_any(call: &ToolCall, names: &[&str]) -> Result<String> {
    optional(call, names)
        .ok_or_else(|| Error::Protocol(format!("{} is missing {}", call.name, names[0])))
}

pub(super) fn normalized(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub(super) fn is_mcp_auth(call: &ToolCall) -> bool {
    normalized(&call.name) == "callmcptool"
        && call
            .arguments
            .get("toolName")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|tool| normalized(tool) == "mcpauth")
}

pub(super) fn smart_mode_approval(
    call: &ToolCall,
    request_field: &str,
    reason_field: &str,
) -> Result<Option<pb::SmartModeApproval>> {
    if !call
        .arguments
        .get(request_field)
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(None);
    }
    let reason = call
        .arguments
        .get(reason_field)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Protocol(format!("{} requires {reason_field}", call.name)))?;
    Ok(Some(pb::SmartModeApproval {
        request_id: call.call_id.clone(),
        reason: reason.to_string(),
    }))
}

pub(super) fn missing(name: &str) -> Error {
    Error::Protocol(format!("{name} returned no result"))
}
