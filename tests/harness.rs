//! A non-Codex harness exercises the same worker paths without a subprocess,
//! native JSON-RPC names or Codex rollout files.
use agentmanager::{
    harness::{Capabilities, Event, Harness, Observer, Operation, Request},
    runtime::Runtime,
    worker,
};
use anyhow::{Result, bail};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
struct MemoryHarness {
    observer: Observer,
    calls: Mutex<Vec<Operation>>,
}
impl Harness for MemoryHarness {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            id: "memory".into(),
            name: "Memory test harness".into(),
            persistent_sessions: true,
            steering: false,
            approvals: true,
            history: true,
            goals: false,
            token_usage: false,
            mcp: true,
            session_images: false,
            sandbox_modes: vec!["read-only".into()],
            approval_policies: vec!["never".into()],
            model_reasoning_efforts: false,
            reasoning_efforts: vec![],
        }
    }
    fn alive(&self) -> bool {
        true
    }
    fn execute(self: Arc<Self>, request: Request) -> BoxFuture<'static, Result<Value>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(request.operation);
            assert!(
                request.params.get("threadId").is_none(),
                "native session addressing must be adapter-local"
            );
            if let Some(session) = &request.session {
                assert_eq!(session.harness, "memory");
                assert_eq!(session.id, "opaque/1");
            }
            match request.operation {
                Operation::CreateSession | Operation::ResumeSession | Operation::ReadSession => {
                    Ok(json!({"thread":{"id":"opaque/1","cwd":"/test","name":"Portable"}}))
                }
                Operation::ListModels => {
                    Ok(json!({"data":[{"id":"test-model","displayName":"Test model"}]}))
                }
                Operation::ListSessions => Ok(json!({"data":[],"nextCursor":null})),
                Operation::StartTurn => {
                    (self.observer)(Event::TurnAccepted {
                        session: "opaque/1".into(),
                        turn: json!({"id":"turn/1"}),
                    });
                    (self.observer)(Event::TurnStarted {
                        session: "opaque/1".into(),
                        turn: json!({"id":"turn/1"}),
                    });
                    if request.params["completeImmediately"] == true {
                        (self.observer)(Event::TurnCompleted {
                            session: "opaque/1".into(),
                            turn: json!({"id":"turn/1","status":"completed"}),
                        });
                        return Ok(json!({"turn":{"id":"turn/1"}}));
                    }
                    (self.observer)(Event::ApprovalRequested {
                        id: json!(7),
                        kind: agentmanager::harness::ApprovalKind::Command,
                        details: json!({"threadId":"opaque/1","turnId":"turn/1","command":"fixture"}),
                    });
                    Ok(json!({"turn":{"id":"turn/1"}}))
                }
                Operation::InterruptTurn => {
                    (self.observer)(Event::TurnCompleted {
                        session: "opaque/1".into(),
                        turn: json!({"id":"turn/1","status":"interrupted"}),
                    });
                    Ok(json!({}))
                }
                Operation::RenameSession | Operation::UnloadSession | Operation::InjectContext => {
                    Ok(json!({}))
                }
                _ => bail!("not supported by fixture"),
            }
        })
    }
    fn respond_to_approval(
        self: Arc<Self>,
        id: Value,
        response: Value,
    ) -> BoxFuture<'static, Result<()>> {
        Box::pin(async move {
            assert_eq!(id, 7);
            assert_eq!(response["decision"], "accept");
            (self.observer)(Event::TurnCompleted {
                session: "opaque/1".into(),
                turn: json!({"id":"turn/1","status":"completed"}),
            });
            Ok(())
        })
    }
    fn with_board_tools(&self, _: Value, command: &str, args: &[String]) -> Result<Value> {
        Ok(json!({"tools":{"program":command,"args":args}}))
    }
    fn import_instructions(&self, _: &Value) -> Result<String> {
        Ok("Memory instructions".into())
    }
    fn local_messages(&self, _: &Path) -> Result<Vec<Value>> {
        bail!("No native files")
    }
}
async fn memory(path: Option<std::path::PathBuf>) -> Arc<Runtime> {
    Runtime::spawn_with("memory", path, |observer| async move {
        Ok(Arc::new(MemoryHarness {
            observer,
            calls: Mutex::new(vec![]),
        }) as Arc<dyn Harness>)
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn portable_sessions_events_approvals_and_capabilities_use_real_worker_dispatch() {
    let runtime = memory(None).await;
    let status = worker::dispatch(runtime.clone(), "manager/status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["harness"]["id"], "memory");
    assert!(
        !status["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("session-goals"))
    );
    let created=worker::dispatch(runtime.clone(),"manager/harness/call",json!({"operation":"create_session","params":{"sandbox":"read-only","approvalPolicy":"never"}})).await.unwrap();
    assert_eq!(
        created["thread"]["sessionRef"],
        json!({"harness":"memory","id":"opaque/1"})
    );
    assert!(
        worker::dispatch(
            runtime.clone(),
            "thread/start",
            json!({"sandbox":"danger-full-access"})
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("cannot enforce")
    );
    assert!(
        worker::dispatch(
            runtime.clone(),
            "manager/harness/call",
            json!({"operation":"read_session","session":{"harness":"codex","id":"opaque/1"}})
        )
        .await
        .is_err()
    );
    let mut events = runtime.events.subscribe();
    worker::dispatch(runtime.clone(),"manager/harness/call",json!({"operation":"start_turn","session":{"harness":"memory","id":"opaque/1"},"params":{"input":[{"type":"text","text":"test"}]}})).await.unwrap();
    assert_eq!(runtime.status()["active"]["opaque/1"], "turn/1");
    assert!(events.try_recv().is_ok());
    let (a, b) = tokio::join!(
        worker::dispatch(
            runtime.clone(),
            "manager/respond_to_approval",
            json!({"requestId":7,"result":{"decision":"accept"}})
        ),
        worker::dispatch(
            runtime.clone(),
            "manager/respond_to_approval",
            json!({"requestId":7,"result":{"decision":"accept"}})
        )
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(runtime.status()["active"].as_object().unwrap().is_empty());
    assert!(
        worker::dispatch(
            runtime.clone(),
            "thread/goal/get",
            json!({"threadId":"opaque/1"})
        )
        .await
        .is_err()
    );
    assert!(
        worker::dispatch(runtime.clone(), "manager/usage", json!({}))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn durable_bindings_refuse_cross_harness_reuse_before_factory_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.json");
    let runtime = memory(Some(path.clone())).await;
    drop(runtime);
    let result = Runtime::spawn_with("codex", Some(path), |_| async {
        panic!("wrong harness must be rejected before spawning")
    })
    .await;
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("another harness")
    );
}
#[tokio::test]
async fn no_steering_keeps_notifications_queued_without_interrupting_turn() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = memory(Some(dir.path().join("sessions.json"))).await;
    let id = uuid::Uuid::new_v4().to_string();
    worker::dispatch(runtime.clone(),"manager/agent/register",json!({"id":id,"host":"http://127.0.0.1:1","token":"isolated-test","cwd":dir.path(),"persona":"Test","settings":{"sandbox":"read-only","approvalPolicy":"never"}})).await.unwrap();
    worker::dispatch(
        runtime.clone(),
        "manager/agent/deliver",
        json!({"id":id,"notifications":[{"id":1}]}),
    )
    .await
    .unwrap();
    let queued = worker::dispatch(
        runtime.clone(),
        "manager/agent/deliver",
        json!({"id":id,"notifications":[{"id":2}]}),
    )
    .await;
    assert!(queued.unwrap_err().to_string().contains("remain queued"));
    assert_eq!(runtime.status()["active"]["opaque/1"], "turn/1");
    worker::dispatch(
        runtime.clone(),
        "manager/respond_to_approval",
        json!({"requestId":7,"result":{"decision":"accept"}}),
    )
    .await
    .unwrap();
    worker::dispatch(
        runtime,
        "manager/agent/deliver",
        json!({"id":id,"notifications":[{"id":2}]}),
    )
    .await
    .unwrap();
    let journal: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("sessions.agents.json")).unwrap())
            .unwrap();
    // with_extension replaces .json, so the journal is sessions.agents.json.
    assert_eq!(journal[&id]["harness"], "memory");
    assert_eq!(journal[&id]["accepted"], json!([1, 2]));
}

#[tokio::test]
async fn completed_turn_does_not_become_active_when_start_response_arrives() {
    let runtime = memory(None).await;
    worker::dispatch(
        runtime.clone(),
        "turn/start",
        json!({"threadId":"opaque/1","completeImmediately":true}),
    )
    .await
    .unwrap();
    assert!(runtime.status()["active"].as_object().unwrap().is_empty());
}
