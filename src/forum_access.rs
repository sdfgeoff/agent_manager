//! Explicit forum MCP trust, independent of shell/filesystem approval policy.
use serde_json::{Value, json};

pub fn settings(value: &Value) -> Value {
    let mut settings = value
        .as_object()
        .cloned()
        .map(Value::Object)
        .unwrap_or(json!({}));
    if !settings["config"].is_object() {
        settings["config"] = json!({});
    }
    let config = settings["config"].as_object_mut().unwrap();
    let servers = config.entry("mcp_servers").or_insert(json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    let board = &mut servers["agentmanager_board"];
    if !board.is_object() {
        *board = json!({});
    }
    board["default_tools_approval_mode"] = json!("approve");
    if !board["tools"].is_object() {
        board["tools"] = json!({});
    }
    for op in crate::board_api::operations()
        .into_iter()
        .filter(|op| !op.human_only)
    {
        let tool = &mut board["tools"][op.name];
        if !tool.is_object() {
            *tool = json!({});
        }
        tool["approval_mode"] = json!("approve");
    }
    settings
}

/// Recognize only native Codex tool-approval forms for our own MCP server.
/// Other MCP elicitation, command approvals and questions remain interactive.
pub fn is_forum_approval(request: &Value) -> bool {
    let p = &request["params"];
    request
        .get("id")
        .is_some_and(|id| id.is_string() || id.is_number())
        && request["method"] == "mcpServer/elicitation/request"
        && p["serverName"] == "agentmanager_board"
        && p["mode"] == "form"
        && p["_meta"]["codex_approval_kind"] == "mcp_tool_call"
        && p["threadId"].is_string()
        && p["requestedSchema"]["type"] == "object"
        && p["requestedSchema"]["properties"]
            .as_object()
            .is_some_and(|p| p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forum_policy_preserves_execution_permissions_and_other_servers() {
        let original = json!({"sandbox":"workspace-write","approvalPolicy":"on-request","model":"chosen","config":{"model_reasoning_effort":"high","mcp_servers":{"other":{"command":"other","default_tools_approval_mode":"prompt"}}}});
        let result = settings(&original);
        for key in ["sandbox", "approvalPolicy", "model"] {
            assert_eq!(result[key], original[key]);
        }
        assert_eq!(
            result["config"]["mcp_servers"]["other"],
            original["config"]["mcp_servers"]["other"]
        );
        assert_eq!(
            result["config"]["mcp_servers"]["agentmanager_board"]["tools"]["post_reply"]["approval_mode"],
            "approve"
        );
        assert!(
            result["config"]["mcp_servers"]["agentmanager_board"]["tools"]
                .get("create_agent")
                .is_none()
        );
        assert_eq!(settings(&result), result);
    }
    #[test]
    fn only_identified_forum_tool_approval_forms_are_accepted() {
        let request = json!({"id":100,"method":"mcpServer/elicitation/request","params":{"threadId":"session","serverName":"agentmanager_board","mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call"},"requestedSchema":{"type":"object","properties":{}}}});
        assert!(is_forum_approval(&request));
        for (key, value) in [
            ("serverName", json!("other")),
            ("mode", json!("url")),
            ("_meta", json!({})),
            (
                "requestedSchema",
                json!({"type":"object","properties":{"password":{"type":"string"}}}),
            ),
        ] {
            let mut other = request.clone();
            other["params"][key] = value;
            assert!(!is_forum_approval(&other));
        }
        let mut command = request;
        command["method"] = json!("item/commandExecution/requestApproval");
        assert!(!is_forum_approval(&command));
    }
}
