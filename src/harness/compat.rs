//! Compatibility with existing server/browser RPCs. New adapters implement the
//! Harness operations, not this method-name protocol.
use super::{ApprovalKind, Event, Operation};
use anyhow::{Result, bail};
use serde_json::{Value, json};
pub fn operation(method: &str) -> Result<Operation> {
    Ok(match method {
        "model/list" => Operation::ListModels,
        "thread/start" => Operation::CreateSession,
        "thread/resume" => Operation::ResumeSession,
        "thread/read" => Operation::ReadSession,
        "thread/list" => Operation::ListSessions,
        "thread/turns/list" => Operation::ReadTurns,
        "thread/items/list" => Operation::ReadItems,
        "thread/name/set" => Operation::RenameSession,
        "thread/archive" => Operation::ArchiveSession,
        "thread/unarchive" => Operation::UnarchiveSession,
        "thread/fork" => Operation::ForkSession,
        "thread/unsubscribe" => Operation::UnloadSession,
        "thread/inject_items" => Operation::InjectContext,
        "turn/start" => Operation::StartTurn,
        "turn/steer" => Operation::SteerTurn,
        "turn/interrupt" => Operation::InterruptTurn,
        "thread/goal/get" => Operation::GetGoal,
        "thread/goal/set" => Operation::SetGoal,
        "thread/goal/clear" => Operation::ClearGoal,
        "account/read" => Operation::ReadAccount,
        "account/rateLimits/read" => Operation::ReadRateLimits,
        _ => bail!("Unsupported method: {method}"),
    })
}
pub fn event(event: Event) -> Value {
    let (method, params) = match event {
        Event::TurnAccepted { session, turn } => (
            "manager/turnAccepted".into(),
            json!({"threadId":session,"turn":turn}),
        ),
        Event::TurnStarted { session, turn } => (
            "turn/started".into(),
            json!({"threadId":session,"turn":turn}),
        ),
        Event::TurnCompleted { session, turn } => (
            "turn/completed".into(),
            json!({"threadId":session,"turn":turn}),
        ),
        Event::ApprovalRequested { id, kind, details } => {
            {
                let method = match kind {
                    ApprovalKind::Command => "item/commandExecution/requestApproval".into(),
                    ApprovalKind::FileChange => "item/fileChange/requestApproval".into(),
                    ApprovalKind::Question => "item/tool/requestUserInput".into(),
                    ApprovalKind::Extension(name) => name,
                };
                return json!({"id":id,"method":method,"params":details});
            };
        }
        Event::ItemUpdated { phase, details } => (format!("item/{phase}"), details),
        Event::TextDelta { details } => ("item/agentMessage/delta".into(), details),
        Event::UsageUpdated { details } => ("thread/tokenUsage/updated".into(), details),
        Event::SessionRenamed { details } => ("thread/name/updated".into(), details),
        Event::Exited => ("manager/codexExited".into(), json!({})),
        Event::Notice { name, details } => (name, details),
    };
    json!({"method":method,"params":params})
}

pub fn method(operation: Operation) -> &'static str {
    match operation {
        Operation::ListModels => "model/list",
        Operation::CreateSession => "thread/start",
        Operation::ResumeSession => "thread/resume",
        Operation::ReadSession => "thread/read",
        Operation::ListSessions => "thread/list",
        Operation::ReadTurns => "thread/turns/list",
        Operation::ReadItems => "thread/items/list",
        Operation::RenameSession => "thread/name/set",
        Operation::ArchiveSession => "thread/archive",
        Operation::UnarchiveSession => "thread/unarchive",
        Operation::ForkSession => "thread/fork",
        Operation::UnloadSession => "thread/unsubscribe",
        Operation::InjectContext => "thread/inject_items",
        Operation::StartTurn => "turn/start",
        Operation::SteerTurn => "turn/steer",
        Operation::InterruptTurn => "turn/interrupt",
        Operation::GetGoal => "thread/goal/get",
        Operation::SetGoal => "thread/goal/set",
        Operation::ClearGoal => "thread/goal/clear",
        Operation::ReadAccount => "account/read",
        Operation::ReadRateLimits => "account/rateLimits/read",
    }
}

/// Validate before translating so server settings persistence and worker guards
/// cannot be bypassed by using the new RPC spelling.
pub fn request(request: super::Request, harness: &str) -> Result<(&'static str, Value)> {
    let mut params = request.params;
    anyhow::ensure!(params.is_object(), "Parameters must be an object");
    if let Some(reference) = request.session {
        anyhow::ensure!(
            reference.harness == harness,
            "Session belongs to a different harness; explicit migration required"
        );
        anyhow::ensure!(!reference.id.is_empty(), "Session id required");
        anyhow::ensure!(
            params["threadId"].is_null() || params["threadId"] == reference.id,
            "Conflicting session identifiers"
        );
        params["threadId"] = json!(reference.id);
    } else {
        anyhow::ensure!(
            params["threadId"].is_null(),
            "Use a harness-qualified session reference"
        );
        anyhow::ensure!(
            matches!(
                request.operation,
                Operation::ListModels
                    | Operation::CreateSession
                    | Operation::ListSessions
                    | Operation::ReadAccount
                    | Operation::ReadRateLimits
            ),
            "A harness-qualified session reference is required"
        );
    }
    let method = if request.operation == Operation::ListSessions {
        "manager/list"
    } else {
        method(request.operation)
    };
    anyhow::ensure!(
        crate::runtime::allowed(method) || method == "manager/list",
        "Operation is worker-internal"
    );
    Ok((method, params))
}
