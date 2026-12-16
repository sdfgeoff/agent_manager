use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
};

type Reply = std::result::Result<Value, String>;
struct PendingCall {
    sender: oneshot::Sender<Reply>,
    method: String,
    thread: Option<String>,
}
pub struct CodexAdapter {
    writer: mpsc::Sender<Value>,
    pending: Mutex<HashMap<String, PendingCall>>,
    requests: Mutex<HashMap<String, Value>>,
    observer: super::Observer,
    alive: std::sync::atomic::AtomicBool,
}

impl CodexAdapter {
    pub async fn spawn(binary: &str, observer: super::Observer) -> Result<Arc<Self>> {
        let mut child = Command::new(binary)
            .args(["app-server", "--listen", "stdio://"])
            .env_remove("AGENTMANAGER_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context(
                "Cannot start Codex; install Codex CLI and sign in with `codex login` first",
            )?;
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (tx, mut rx) = mpsc::channel::<Value>(128);
        let codex = Arc::new(Self {
            writer: tx,
            pending: Mutex::new(HashMap::new()),
            requests: Mutex::new(HashMap::new()),
            observer,
            alive: std::sync::atomic::AtomicBool::new(true),
        });
        let state = codex.clone();
        tokio::spawn(async move {
            let write = async move {
                while let Some(value) = rx.recv().await {
                    let mut line = serde_json::to_vec(&value)?;
                    line.push(b'\n');
                    stdin.write_all(&line).await?;
                    stdin.flush().await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let read = {
                let state = state.clone();
                async move {
                    while let Some(line) = lines.next_line().await? {
                        if let Ok(message) = serde_json::from_str::<Value>(&line) {
                            state.incoming(message);
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                }
            };
            tokio::select! {
                result=write=>{if let Err(error)=result {tracing::error!(%error,"Codex input closed");}},
                result=read=>{if let Err(error)=result {tracing::error!(%error,"Codex output closed");}},
                result=child.wait()=>{tracing::warn!(?result,"Codex process exited");},
            }
            state
                .alive
                .store(false, std::sync::atomic::Ordering::Release);
            for (_, tx) in state.pending.lock().unwrap().drain() {
                let _ = tx
                    .sender
                    .send(Err("Codex process exited; restart the worker".into()));
            }
            state.requests.lock().unwrap().clear();
            (state.observer)(super::Event::Exited);
        });
        codex.call("initialize",json!({"clientInfo":{"name":"agentmanager","title":"Agent Manager","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        codex.writer.send(json!({"method":"initialized"})).await?;
        Ok(codex)
    }

    fn incoming(&self, message: Value) {
        if message.get("method").is_none() {
            if let Some(id) = message.get("id").and_then(Value::as_str)
                && let Some(tx) = self.pending.lock().unwrap().remove(id)
            {
                let reply = if let Some(error) = message.get("error") {
                    Err(error.to_string())
                } else {
                    Ok(message.get("result").cloned().unwrap_or(Value::Null))
                };
                if tx.method == "turn/start"
                    && let Some(thread) = tx.thread
                    && let Ok(value) = &reply
                    && value["turn"]["id"].is_string()
                {
                    (self.observer)(super::Event::TurnAccepted {
                        session: thread,
                        turn: value["turn"].clone(),
                    });
                }
                let _ = tx.sender.send(reply);
            }
            return;
        }
        if let Some(id) = message.get("id") {
            self.requests
                .lock()
                .unwrap()
                .insert(id.to_string(), message.clone());
        }
        let details = message["params"].clone();
        let event = if let Some(id) = message.get("id") {
            super::Event::ApprovalRequested {
                id: id.clone(),
                kind: match message["method"].as_str().unwrap_or_default() {
                    "item/commandExecution/requestApproval" => super::ApprovalKind::Command,
                    "item/fileChange/requestApproval" => super::ApprovalKind::FileChange,
                    "item/tool/requestUserInput" => super::ApprovalKind::Question,
                    name => super::ApprovalKind::Extension(name.into()),
                },
                details,
            }
        } else {
            match message["method"].as_str().unwrap_or_default() {
                "turn/started" => super::Event::TurnStarted {
                    session: details["threadId"].as_str().unwrap_or_default().into(),
                    turn: details["turn"].clone(),
                },
                "turn/completed" => {
                    let thread = details["threadId"].as_str().unwrap_or_default();
                    let completed = details["turn"]["id"].as_str();
                    self.requests.lock().unwrap().retain(|_, v| {
                        v["params"]["threadId"].as_str() != Some(thread)
                            || (completed.is_some() && v["params"]["turnId"].as_str() != completed)
                    });
                    super::Event::TurnCompleted {
                        session: thread.into(),
                        turn: details["turn"].clone(),
                    }
                }
                "item/started" => super::Event::ItemUpdated {
                    phase: "started".into(),
                    details,
                },
                "item/completed" => {
                    if let Some(item) = details["item"]["id"].as_str() {
                        self.requests
                            .lock()
                            .unwrap()
                            .retain(|_, v| v["params"]["itemId"].as_str() != Some(item));
                    }
                    super::Event::ItemUpdated {
                        phase: "completed".into(),
                        details,
                    }
                }
                "item/agentMessage/delta" => super::Event::TextDelta { details },
                "thread/tokenUsage/updated" => super::Event::UsageUpdated { details },
                "thread/name/updated" => super::Event::SessionRenamed { details },
                name => super::Event::Notice {
                    name: name.into(),
                    details,
                },
            }
        };
        (self.observer)(event);
    }

    pub fn alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Acquire)
    }
    async fn call(self: &Arc<Self>, method: &str, params: Value) -> Result<Value> {
        if !self.alive() {
            bail!("Codex process exited; restart the worker");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(
            id.clone(),
            PendingCall {
                sender: tx,
                method: method.to_owned(),
                thread: params["threadId"].as_str().map(str::to_owned),
            },
        );
        let _guard = CallGuard {
            state: self.clone(),
            id: id.clone(),
        };
        self.writer
            .send(json!({"id":id,"method":method,"params":params}))
            .await?;
        let value = tokio::time::timeout(Duration::from_secs(80), rx)
            .await
            .context("Codex request timed out; check the session before retrying")??;
        let value = value.map_err(|e| anyhow::anyhow!(e))?;
        Ok(value)
    }
    async fn respond(&self, params: Value) -> Result<Value> {
        let id = params.get("requestId").context("requestId is required")?;
        let result = params.get("result").context("result is required")?;
        let request = self
            .requests
            .lock()
            .unwrap()
            .remove(&id.to_string())
            .context("Request has already been answered or is no longer pending")?;
        if let Err(error) = self.writer.send(json!({"id":id,"result":result})).await {
            self.requests
                .lock()
                .unwrap()
                .insert(id.to_string(), request);
            return Err(error.into());
        }
        (self.observer)(super::Event::Notice {
            name: "manager/requestsChanged".into(),
            details: json!({}),
        });
        Ok(json!({"ok":true}))
    }
}
struct CallGuard {
    state: Arc<CodexAdapter>,
    id: String,
}
impl Drop for CallGuard {
    fn drop(&mut self) {
        self.state.pending.lock().unwrap().remove(&self.id);
    }
}

impl super::Harness for CodexAdapter {
    fn capabilities(&self) -> super::Capabilities {
        super::Capabilities {
            id: "codex".into(),
            name: "Codex".into(),
            persistent_sessions: true,
            steering: true,
            approvals: true,
            history: true,
            goals: true,
            token_usage: true,
            mcp: true,
            session_images: true,
            sandbox_modes: vec![
                "read-only".into(),
                "workspace-write".into(),
                "danger-full-access".into(),
            ],
            approval_policies: vec!["on-request".into(), "untrusted".into(), "never".into()],
            model_reasoning_efforts: true,
            reasoning_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
        }
    }
    fn alive(&self) -> bool {
        self.alive()
    }
    fn execute(
        self: Arc<Self>,
        request: super::Request,
    ) -> futures_util::future::BoxFuture<'static, Result<Value>> {
        Box::pin(async move {
            use super::Operation::*;
            let method = match request.operation {
                ListModels => "model/list",
                CreateSession => "thread/start",
                ResumeSession => "thread/resume",
                ReadSession => "thread/read",
                ListSessions => "thread/list",
                ReadTurns => "thread/turns/list",
                ReadItems => "thread/items/list",
                RenameSession => "thread/name/set",
                ArchiveSession => "thread/archive",
                UnarchiveSession => "thread/unarchive",
                ForkSession => "thread/fork",
                UnloadSession => "thread/unsubscribe",
                InjectContext => "thread/inject_items",
                StartTurn => "turn/start",
                SteerTurn => "turn/steer",
                InterruptTurn => "turn/interrupt",
                GetGoal => "thread/goal/get",
                SetGoal => "thread/goal/set",
                ClearGoal => "thread/goal/clear",
                ReadAccount => "account/read",
                ReadRateLimits => "account/rateLimits/read",
            };
            let mut params = request.params;
            if let Some(effort) = params.get("reasoningEffort").cloned() {
                if !params["config"].is_object() {
                    params["config"] = json!({});
                }
                if effort.is_null() {
                    params["config"]
                        .as_object_mut()
                        .unwrap()
                        .remove("model_reasoning_effort");
                } else {
                    params["config"]["model_reasoning_effort"] = effort;
                }
                params.as_object_mut().unwrap().remove("reasoningEffort");
            }
            if request.operation == super::Operation::ListSessions {
                params["sortKey"] = json!("updated_at");
                params["sortDirection"] = json!("desc");
                params["sourceKinds"] = json!(["cli", "vscode", "appServer", "exec"]);
                params["modelProviders"] = json!([]);
                params.as_object_mut().unwrap().remove("cwd");
                if !params["cursor"].is_string() {
                    params.as_object_mut().unwrap().remove("cursor");
                }
                if params["archived"] != true {
                    params.as_object_mut().unwrap().remove("archived");
                }
            }
            if let Some(session) = request.session {
                params["threadId"] = json!(session.id);
            }
            self.call(method, params).await
        })
    }
    fn respond_to_approval(
        self: Arc<Self>,
        id: Value,
        response: Value,
    ) -> futures_util::future::BoxFuture<'static, Result<()>> {
        Box::pin(async move {
            self.respond(json!({"requestId":id,"result":response}))
                .await?;
            Ok(())
        })
    }
    fn with_board_tools(&self, mut config: Value, command: &str, args: &[String]) -> Result<Value> {
        if !config.is_object() {
            config = json!({});
        }
        let servers = config
            .as_object_mut()
            .unwrap()
            .entry("mcp_servers")
            .or_insert(json!({}));
        anyhow::ensure!(servers.is_object(), "Invalid MCP configuration");
        // Keep the forum's tool policy while pinning its trusted transport.
        let policy = servers["agentmanager_board"].clone();
        servers["agentmanager_board"] = json!({"command":command,"args":args,"required":true,
            "default_tools_approval_mode":"approve"});
        if policy["tools"].is_object() {
            servers["agentmanager_board"]["tools"] = policy["tools"].clone();
        }
        Ok(config)
    }
    fn import_instructions(&self, session: &Value) -> Result<String> {
        import_instructions(session)
    }
    fn local_messages(&self, path: &std::path::Path) -> Result<Vec<Value>> {
        read_messages(path)
    }
    fn session_images(&self, session: &Value, item: &str) -> Result<Value> {
        super::codex_images::read(session, item)
    }
}

fn import_instructions(thread: &Value) -> Result<String> {
    if let Some(s) = thread["developerInstructions"].as_str() {
        return Ok(s.into());
    }
    // Codex stores custom developer text as separate content blocks in its rollout.
    // Exclude generated harness blocks; never import base/model/system instructions.
    if let Some(path) = thread["path"].as_str() {
        use std::io::{BufRead, BufReader};
        let file = std::fs::File::open(path)
            .context("Cannot read the session rollout to import custom instructions")?;
        let mut found = String::new();
        for line in BufReader::new(file).lines() {
            let line = line?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let p = &v["payload"];
            if v["type"] == "response_item"
                && p["role"] == "developer"
                && let Some(content) = p["content"].as_array()
            {
                let blocks = content
                    .iter()
                    .filter_map(|c| c["text"].as_str())
                    .filter(|s| {
                        ![
                            "<skills_instructions>",
                            "<permissions instructions>",
                            "<collaboration_mode>",
                            "<multi_agent_role>",
                            "<multi_agent_mode>",
                            "<app_context>",
                        ]
                        .iter()
                        .any(|prefix| s.trim_start().starts_with(prefix))
                    })
                    .collect::<Vec<_>>();
                if !blocks.is_empty() {
                    found = blocks.join("\n\n");
                }
            }
        }
        return Ok(found);
    }
    Ok(String::new())
}

pub fn read_messages(path: &std::path::Path) -> Result<Vec<Value>> {
    use std::io::BufRead;
    let mut messages = Vec::new();
    for line in std::io::BufReader::new(std::fs::File::open(path)?).lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if v["type"] == "response_item"
            && v["payload"]["type"] == "message"
            && matches!(v["payload"]["role"].as_str(), Some("user" | "assistant"))
        {
            // Index only searchable text, never retain image blobs or injected
            // developer/system instruction payloads in the intermediate list.
            let item = &v["payload"];
            let mut text = item["text"].as_str().unwrap_or_default().to_owned();
            for block in item["content"].as_array().into_iter().flatten() {
                if let Some(value) = block["text"].as_str() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(value);
                }
            }
            if !text.is_empty() {
                messages.push(json!({"role":item["role"],"text":text}));
            }
        }
    }
    Ok(messages)
}
