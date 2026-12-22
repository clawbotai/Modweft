//! Converts server-local Tool completions into Tool results.
use serde_json::Value;

use crate::{
    cursor::{protocol::proto::agent::v1 as pb, tools::codec as interaction},
    model::{ToolCall, ToolResult},
    Error, Result,
};

use super::{now_ms, ToolCompletion};

const SUBAGENTS_DISABLED_REMINDER: &str = "<system_reminder>The user has disabled the subagent model. Please remind the user to enable it in Cursor Settings → Models → Explore Subagent Model.</system_reminder>";

pub(crate) fn local(call: &ToolCall, message_index: usize) -> Result<ToolCompletion> {
    match normalized(&call.name).as_str() {
        "todowrite" => todo_write(call),
        "updatecurrentstep" => update_current_step(call, message_index),
        _ => Err(Error::Protocol(format!("unsupported tool: {}", call.name))),
    }
}

pub(crate) fn subagents_disabled(call: &ToolCall) -> Result<ToolCompletion> {
    let mut rendered = interaction::render_tool_call(call, false)?;
    let Some(pb::tool_call::Tool::TaskToolCall(tool)) = rendered.tool.as_mut() else {
        return Err(Error::Protocol("Task has no Cursor representation".into()));
    };
    tool.result = Some(pb::TaskResult {
        result: Some(pb::task_result::Result::Error(pb::TaskError {
            error: SUBAGENTS_DISABLED_REMINDER.into(),
        })),
    });
    let tool = rendered
        .tool
        .ok_or_else(|| Error::Protocol("Task has no Cursor representation".into()))?;
    Ok(ToolCompletion::new(
        call,
        now_ms(),
        ToolResult {
            call_id: call.call_id.clone(),
            content: SUBAGENTS_DISABLED_REMINDER.into(),
            is_error: true,
            image: None,
        },
        tool,
    ))
}

fn todo_write(call: &ToolCall) -> Result<ToolCompletion> {
    let todos = todo_items(&call.arguments);
    let total_count = todos.len() as i32;
    let was_merge = call
        .arguments
        .get("merge")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut rendered = interaction::render_tool_call(call, false)?;
    let Some(pb::tool_call::Tool::UpdateTodosToolCall(tool)) = rendered.tool.as_mut() else {
        return Err(Error::Protocol(
            "TodoWrite has no Cursor representation".into(),
        ));
    };
    tool.result = Some(pb::UpdateTodosResult {
        result: Some(pb::update_todos_result::Result::Success(
            pb::UpdateTodosSuccess {
                todos,
                total_count,
                was_merge,
            },
        )),
    });
    let tool = rendered
        .tool
        .ok_or_else(|| Error::Protocol("TodoWrite has no Cursor representation".into()))?;
    Ok(ToolCompletion::new(
        call,
        now_ms(),
        ToolResult {
            call_id: call.call_id.clone(),
            content: call.arguments.to_string(),
            is_error: false,
            image: None,
        },
        tool,
    ))
}

fn update_current_step(call: &ToolCall, message_index: usize) -> Result<ToolCompletion> {
    let current_step = call
        .arguments
        .get("current_step")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut rendered = interaction::render_tool_call(call, false)?;
    let Some(pb::tool_call::Tool::CommunicateUpdateToolCall(tool)) = rendered.tool.as_mut() else {
        return Err(Error::Protocol(
            "UpdateCurrentStep has no Cursor representation".into(),
        ));
    };
    let message_index = u32::try_from(message_index)
        .map_err(|_| Error::Protocol("Cursor message index space exhausted".into()))?;
    tool.result = Some(pb::CommunicateUpdateResult {
        result: Some(pb::communicate_update_result::Result::Success(
            pb::CommunicateUpdateSuccess {
                current_step: current_step.clone(),
                message_index,
            },
        )),
    });
    let tool = rendered
        .tool
        .ok_or_else(|| Error::Protocol("UpdateCurrentStep has no Cursor representation".into()))?;
    Ok(ToolCompletion::new(
        call,
        now_ms(),
        ToolResult {
            call_id: call.call_id.clone(),
            content: serde_json::json!({
                "success": {
                    "current_step": current_step,
                    "message_index": message_index,
                }
            })
            .to_string(),
            is_error: false,
            image: None,
        },
        tool,
    ))
}

pub(crate) fn todo_items(arguments: &Value) -> Vec<pb::TodoItem> {
    arguments
        .get("todos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|todo| pb::TodoItem {
            id: text(todo, "id"),
            content: text(todo, "content"),
            status: match todo
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
            {
                "in_progress" => pb::TodoStatus::InProgress as i32,
                "completed" => pb::TodoStatus::Completed as i32,
                "cancelled" => pb::TodoStatus::Cancelled as i32,
                _ => pb::TodoStatus::Pending as i32,
            },
            created_at: 0,
            updated_at: 0,
            dependencies: todo
                .get("dependencies")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        })
        .collect()
}

fn text(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into()
}

use crate::cursor::tools::args::normalized;
pub(crate) fn mcp_failure(call: &ToolCall, error: String) -> Result<ToolCompletion> {
    let server = call
        .arguments
        .get("server")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let tool_name = call
        .arguments
        .get("toolName")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let arguments = call
        .arguments
        .get("arguments")
        .and_then(serde_json::Value::as_object)
        .map(interaction::json_object_to_prost)
        .unwrap_or_default();
    Ok(ToolCompletion::new(
        call,
        now_ms(),
        ToolResult {
            call_id: call.call_id.clone(),
            content: error.clone(),
            is_error: true,
            image: None,
        },
        pb::tool_call::Tool::McpToolCall(pb::McpToolCall {
            args: Some(pb::McpArgs {
                name: format!("{server}-{tool_name}"),
                args: arguments,
                tool_call_id: call.call_id.clone(),
                provider_identifier: server.into(),
                tool_name: tool_name.into(),
                server_identifier: server.into(),
                ..Default::default()
            }),
            result: Some(pb::McpToolResult {
                result: Some(pb::mcp_tool_result::Result::Error(pb::McpToolError {
                    error,
                    read_tool_def_reminder: String::new(),
                })),
            }),
            description: call
                .arguments
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        }),
    ))
}
pub(super) fn complete_state(
    pending: PendingExec,
    result: &pb::McpStateExecResult,
) -> Result<ToolCompletion> {
    let call = &pending.call;
    let server_filter = call.arguments.get("server").and_then(Value::as_str);
    let tool_filter = call.arguments.get("toolName").and_then(Value::as_str);
    if tool_filter.is_some() && server_filter.is_none() {
        return Err(Error::Protocol(
            "GetMcpTools toolName requires server".into(),
        ));
    }
    let pattern = call
        .arguments
        .get("pattern")
        .and_then(Value::as_str)
        .map(regex::Regex::new)
        .transpose()
        .map_err(|error| Error::Protocol(format!("invalid GetMcpTools pattern: {error}")))?;
    let args = pb::GetMcpToolsArgs {
        server: server_filter.map(str::to_string),
        tool_name: tool_filter.map(str::to_string),
        pattern: call
            .arguments
            .get("pattern")
            .and_then(Value::as_str)
            .map(str::to_string),
        tool_call_id: call.call_id.clone(),
    };
    let (content, is_error, result) = match result
        .result
        .as_ref()
        .ok_or_else(|| Error::Protocol("McpStateExecResult is missing result".into()))?
    {
        pb::mcp_state_exec_result::Result::Success(success) => {
            let mut matches = Vec::new();
            for server in success.servers.iter().filter(|server| {
                server_filter.is_none_or(|value| value == server.server_identifier)
            }) {
                let status = server.status.as_deref().unwrap_or("unknown");
                let server_matches_pattern = pattern
                    .as_ref()
                    .is_none_or(|pattern| pattern.is_match(&server.server_identifier));
                let mut matched_tool = false;
                for tool in &server.tools {
                    if tool_filter.is_some_and(|value| value != tool.tool_name)
                        || (!server_matches_pattern
                            && pattern
                                .as_ref()
                                .is_some_and(|pattern| !pattern.is_match(&tool.tool_name)))
                    {
                        continue;
                    }
                    matched_tool = true;
                    matches.push(serde_json::json!({
                        "server": server.server_identifier,
                        "serverName": server.server_name,
                        "serverStatus": status,
                        "toolName": tool.tool_name,
                        "description": tool.description,
                        "inputSchema": schema(tool),
                    }));
                }
                if !matched_tool && server_matches_pattern {
                    matches.push(serde_json::json!({
                        "server": server.server_identifier,
                        "serverName": server.server_name,
                        "serverStatus": status,
                        "tools": [],
                    }));
                }
            }
            let mut content = serde_json::json!({ "tools": matches });
            if server_filter.is_some() {
                let instructions = success
                    .servers
                    .iter()
                    .filter(|server| {
                        server_filter.is_none_or(|value| value == server.server_identifier)
                    })
                    .flat_map(|server| &server.instructions)
                    .map(|value| value.instructions.as_str())
                    .filter(|value| !value.trim().is_empty())
                    .collect::<Vec<_>>();
                if !instructions.is_empty() {
                    content["serverInstructions"] = serde_json::json!(instructions);
                }
            }
            let content = serde_json::to_string_pretty(&content)?;
            let wire = pb::get_mcp_tools_agent_result::Result::Success(pb::GetMcpToolsSuccess {
                content: content.clone(),
                output_file_path: None,
            });
            (content, false, wire)
        }
        pb::mcp_state_exec_result::Result::Error(error) => failure(&error.error),
        pb::mcp_state_exec_result::Result::Rejected(rejected) => failure(&rejected.reason),
    };
    Ok(ToolCompletion::new(
        call,
        pending.started_at_ms,
        ToolResult {
            call_id: call.call_id.clone(),
            content,
            is_error,
            image: None,
        },
        pb::tool_call::Tool::GetMcpToolsToolCall(pb::GetMcpToolsToolCall {
            args: Some(args),
            result: Some(pb::GetMcpToolsAgentResult {
                result: Some(result),
            }),
        }),
    ))
}

fn failure(message: &str) -> (String, bool, pb::get_mcp_tools_agent_result::Result) {
    (
        message.into(),
        true,
        pb::get_mcp_tools_agent_result::Result::Error(pb::GetMcpToolsError {
            error: message.into(),
        }),
    )
}

fn schema(tool: &pb::McpToolDefinition) -> Value {
    let raw = tool.input_schema_json.clone().unwrap_or_else(|| {
        tool.input_schema
            .as_ref()
            .map(prost_json)
            .and_then(|value| serde_json::to_string(&value).ok())
            .unwrap_or_else(|| "{}".into())
    });
    serde_json::from_str(&raw).unwrap_or(Value::String(raw))
}
const PROVIDER_IDENTIFIER: &str = "builtin-semble";

pub(crate) fn semble(
    call: &ToolCall,
    started_at_ms: u64,
    output: std::result::Result<Value, String>,
) -> Result<ToolCompletion> {
    use pb::{mcp_tool_result::Result as McpResult, tool_call::Tool};

    let (tool_name, fallback_description) = match normalized(&call.name).as_str() {
        "semblesearch" => ("search", "Search the codebase"),
        "semblefindrelated" => ("find_related", "Find related code"),
        _ => (call.name.as_str(), "Search the codebase"),
    };
    let description = call
        .arguments
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_description)
        .to_owned();
    let arguments = call
        .arguments
        .as_object()
        .map(|arguments| {
            let mut arguments = arguments.clone();
            arguments.remove("description");
            interaction::json_object_to_prost(&arguments)
        })
        .unwrap_or_default();
    let (content, is_error, result) = match output {
        Ok(value) => {
            let content = serde_json::to_string_pretty(&value)?;
            let structured_content = value.as_object().map(|value| prost_types::Struct {
                fields: interaction::json_object_to_prost(value)
                    .into_iter()
                    .collect(),
            });
            (
                content.clone(),
                false,
                McpResult::Success(pb::McpSuccess {
                    content: vec![pb::McpToolResultContentItem {
                        content: Some(pb::mcp_tool_result_content_item::Content::Text(
                            pb::McpTextContent {
                                text: content,
                                output_location: None,
                            },
                        )),
                    }],
                    is_error: false,
                    structured_content,
                }),
            )
        }
        Err(error) => (
            error.clone(),
            true,
            McpResult::Error(pb::McpToolError {
                error,
                read_tool_def_reminder: String::new(),
            }),
        ),
    };
    Ok(ToolCompletion::new(
        call,
        started_at_ms,
        ToolResult {
            call_id: call.call_id.clone(),
            content,
            is_error,
            image: None,
        },
        Tool::McpToolCall(pb::McpToolCall {
            args: Some(pb::McpArgs {
                name: tool_name.into(),
                args: arguments,
                tool_call_id: call.call_id.clone(),
                provider_identifier: PROVIDER_IDENTIFIER.into(),
                tool_name: tool_name.into(),
                server_identifier: PROVIDER_IDENTIFIER.into(),
                ..Default::default()
            }),
            result: Some(pb::McpToolResult {
                result: Some(result),
            }),
            description: Some(description),
        }),
    ))
}

use super::prost_json;
use crate::cursor::tools::runtime::PendingExec;
