use crate::harness::{Harness, Request, SessionRef};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::broadcast;

pub struct Runtime {
    pub usage: crate::usage::Ledger,
    pub catalog: crate::catalog::Catalog,
    pub agents: crate::agent_runtime::AgentRuntime,
    pub search: Arc<Mutex<crate::search::Index>>,
    pub search_gate: tokio::sync::Mutex<()>,
    backend: OnceLock<Arc<dyn Harness>>,
    requests: Mutex<HashMap<String, Value>>,
    active: Mutex<HashMap<String, String>>,
    pub events: broadcast::Sender<Value>,
}

impl Runtime {
    pub async fn spawn(binary: &str) -> Result<Arc<Self>> {
        Self::spawn_managed(binary, None).await
    }

    pub async fn spawn_managed(
        binary: &str,
        catalog_path: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::spawn_with("codex", catalog_path, |observer| async move {
            Ok(
                crate::harness::codex::CodexAdapter::spawn(binary, observer).await?
                    as Arc<dyn Harness>,
            )
        })
        .await
    }
    pub async fn spawn_with<F, Fut>(
        id: &str,
        catalog_path: Option<std::path::PathBuf>,
        factory: F,
    ) -> Result<Arc<Self>>
    where
        F: FnOnce(crate::harness::Observer) -> Fut,
        Fut: std::future::Future<Output = Result<Arc<dyn Harness>>>,
    {
        if let Some(path) = &catalog_path {
            let marker = path.with_extension("harness.json");
            if marker.exists() {
                let previous: Value = serde_json::from_slice(&std::fs::read(&marker)?)?;
                anyhow::ensure!(
                    previous["harness"].as_str() == Some(id),
                    "Saved worker state belongs to another harness; use a separate credential/catalogue"
                );
            } else if path.exists()
                || ["agents.json", "search.sqlite3", "usage.sqlite3"]
                    .iter()
                    .any(|ext| path.with_extension(ext).exists())
            {
                anyhow::ensure!(
                    id == "codex",
                    "Legacy worker state belongs to Codex; use a separate credential/catalogue"
                );
            }
        }
        let agents = crate::agent_runtime::AgentRuntime::open(catalog_path.as_deref())?;
        let search = crate::search::Index::open(
            catalog_path
                .as_ref()
                .map(|p| p.with_extension("search.sqlite3"))
                .as_deref(),
        )?;
        let usage = crate::usage::Ledger::open(
            catalog_path
                .as_ref()
                .map(|p| p.with_extension("usage.sqlite3"))
                .as_deref(),
        )?;
        let catalog = crate::catalog::Catalog::open(catalog_path.clone())?;
        let runtime = Arc::new(Self {
            catalog,
            usage,
            search: Arc::new(Mutex::new(search)),
            search_gate: tokio::sync::Mutex::new(()),
            agents,
            backend: OnceLock::new(),
            requests: Mutex::new(HashMap::new()),
            active: Mutex::new(HashMap::new()),
            events: broadcast::channel(2048).0,
        });
        let weak = Arc::downgrade(&runtime);
        let observer = Arc::new(move |event| {
            if let Some(state) = weak.upgrade() {
                let state_event = !matches!(&event, crate::harness::Event::Notice { .. });
                state.incoming(crate::harness::compat::event(event), state_event);
            }
        });
        let backend = factory(observer).await?;
        anyhow::ensure!(
            backend.capabilities().id == id,
            "Adapter identity differs from configured harness"
        );
        if let Some(path) = &catalog_path {
            crate::security::private_write(
                &path.with_extension("harness.json"),
                &serde_json::to_vec(&json!({"harness":id}))?,
            )?;
        }
        let _ = runtime.backend.set(backend);
        Ok(runtime)
    }

    fn incoming(&self, message: Value, state_event: bool) {
        if !state_event {
            let _ = self.events.send(message);
            return;
        }
        if let Some(id) = message.get("id") {
            self.requests
                .lock()
                .unwrap()
                .insert(id.to_string(), message.clone());
        }
        let params = &message["params"];
        if message["method"] == "thread/name/updated"
            && let Err(error) = self
                .catalog
                .record("thread/name/updated", params, &json!({}))
        {
            tracing::error!(%error,"Cannot update session catalog");
        }
        match message["method"].as_str().unwrap_or_default() {
            "thread/tokenUsage/updated" => {
                let agent = params["threadId"]
                    .as_str()
                    .and_then(|t| self.agents.agent_id(t));
                if let Err(error) = self.usage.record(params, agent.as_deref()) {
                    tracing::error!(%error,"Cannot record token usage");
                }
            }
            "manager/codexExited" => {
                self.requests.lock().unwrap().clear();
                self.active.lock().unwrap().clear();
            }
            "turn/started" | "manager/turnAccepted" => {
                if let (Some(thread), Some(turn)) =
                    (params["threadId"].as_str(), params["turn"]["id"].as_str())
                {
                    self.agents.started(thread);
                    self.active
                        .lock()
                        .unwrap()
                        .insert(thread.into(), turn.into());
                }
            }
            "turn/completed" => {
                if let Err(error) = self.usage.completed(params) {
                    tracing::error!(%error,"Cannot record usage completion");
                }
                if let Some(thread) = params["threadId"].as_str() {
                    let completed = params["turn"]["id"].as_str();
                    let current = {
                        let mut active = self.active.lock().unwrap();
                        if completed.is_none()
                            || active.get(thread).map(String::as_str) == completed
                        {
                            active.remove(thread);
                            true
                        } else {
                            !active.contains_key(thread)
                        }
                    };
                    if current {
                        self.agents.completed(thread);
                    }
                    self.requests.lock().unwrap().retain(|_, v| {
                        v["params"]["threadId"].as_str() != Some(thread)
                            || (completed.is_some() && v["params"]["turnId"].as_str() != completed)
                    });
                }
            }
            "item/completed" => {
                if let Some(item) = params["item"]["id"].as_str() {
                    self.requests
                        .lock()
                        .unwrap()
                        .retain(|_, v| v["params"]["itemId"].as_str() != Some(item));
                }
            }
            _ => {}
        }
        let _ = self.events.send(message);
    }

    pub fn harness(&self) -> Arc<dyn Harness> {
        self.backend.get().expect("initialized harness").clone()
    }
    pub fn session_ref(&self, id: &str) -> SessionRef {
        SessionRef {
            harness: self.harness().capabilities().id,
            id: id.into(),
        }
    }
    pub fn validate_reference(&self, reference: &SessionRef) -> Result<()> {
        anyhow::ensure!(
            reference.harness == self.harness().capabilities().id,
            "Session belongs to a different harness; explicit migration required"
        );
        anyhow::ensure!(!reference.id.is_empty(), "Session id required");
        Ok(())
    }
    fn validate_settings(&self, params: &Value) -> Result<()> {
        let capabilities = self.harness().capabilities();
        if let Some(mode) = params["sandbox"].as_str() {
            anyhow::ensure!(
                capabilities.sandbox_modes.iter().any(|m| m == mode),
                "Harness cannot enforce requested sandbox: {mode}"
            );
        }
        if let Some(policy) = params["approvalPolicy"].as_str() {
            anyhow::ensure!(
                capabilities.approval_policies.iter().any(|p| p == policy),
                "Harness cannot enforce requested approval policy: {policy}"
            );
        }
        if let Some(effort) = params["reasoningEffort"].as_str() {
            anyhow::ensure!(
                (capabilities.model_reasoning_efforts && !effort.trim().is_empty())
                    || capabilities.reasoning_efforts.iter().any(|e| e == effort),
                "Harness does not support requested reasoning effort: {effort}"
            );
        }
        Ok(())
    }
    pub fn alive(&self) -> bool {
        self.harness().alive()
    }
    pub fn status(&self) -> Value {
        json!({"alive":self.alive(),"requests":self.requests.lock().unwrap().values().collect::<Vec<_>>(),"active":*self.active.lock().unwrap()})
    }
    pub async fn list_sessions(self: &Arc<Self>, params: Value) -> Result<Value> {
        let mut filters = params.clone();
        filters["limit"] = json!(params["limit"].as_u64().unwrap_or(50).clamp(1, 100));
        let mut page = self.call("thread/list", filters).await?;
        if params["cursor"].as_str().is_none() && params["archived"] != true {
            let stored = page["data"]
                .as_array()
                .context("Harness returned an invalid session list")?;
            let mut merged = HashMap::new();
            for thread in self
                .catalog
                .empty_threads()
                .into_iter()
                .chain(stored.iter().cloned())
            {
                if let Some(id) = thread["id"].as_str() {
                    merged.insert(id.to_owned(), thread);
                }
            }
            let mut threads = merged.into_values().collect::<Vec<_>>();
            threads.sort_by(|a, b| {
                b["updatedAt"]
                    .as_i64()
                    .cmp(&a["updatedAt"].as_i64())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            page["data"] = json!(threads);
        }
        Ok(page)
    }
    pub async fn perform(
        self: &Arc<Self>,
        operation: crate::harness::Operation,
        params: Value,
    ) -> Result<Value> {
        self.call(crate::harness::compat::method(operation), params)
            .await
    }
    pub async fn call(self: &Arc<Self>, method: &str, params: Value) -> Result<Value> {
        if !self.alive() {
            bail!("Harness process exited; check the session before retrying");
        }
        let operation = crate::harness::compat::operation(method)?;
        operation.check(&self.harness().capabilities())?;
        let reference = params["threadId"].as_str().map(|id| SessionRef {
            harness: self.harness().capabilities().id,
            id: id.into(),
        });
        self.validate_settings(&params)?;
        let mut adapter_params = params.clone();
        adapter_params
            .as_object_mut()
            .context("Parameters must be an object")?
            .remove("threadId");
        let mut value = self
            .harness()
            .execute(Request {
                operation,
                session: reference,
                params: adapter_params,
            })
            .await?;
        if let Some(id) = value["thread"]["id"].as_str().map(str::to_owned) {
            value["thread"]["sessionRef"] = serde_json::to_value(self.session_ref(&id))?;
        }
        self.catalog.record(method, &params, &value)?;
        if matches!(method, "thread/start" | "thread/resume" | "turn/start") {
            let thread = value["thread"]["id"]
                .as_str()
                .or_else(|| params["threadId"].as_str());
            if let Some(thread) = thread
                && let Err(error) = self.usage.configure(
                    thread,
                    method == "thread/start",
                    params["model"].as_str().or_else(|| value["model"].as_str()),
                )
            {
                tracing::error!(%error,"Cannot record usage metadata");
            }
        }
        if matches!(
            method,
            "thread/start"
                | "thread/name/set"
                | "turn/start"
                | "thread/archive"
                | "thread/unarchive"
                | "thread/fork"
        ) {
            let _ = self
                .events
                .send(json!({"method":"manager/sessionsChanged","params":{}}));
        }
        Ok(value)
    }
    pub async fn respond(&self, params: Value) -> Result<Value> {
        let id = params.get("requestId").context("requestId is required")?;
        let result = params.get("result").context("result is required")?;
        let request = self
            .requests
            .lock()
            .unwrap()
            .remove(&id.to_string())
            .context("Request has already been answered or is no longer pending")?;
        if let Err(error) = self
            .harness()
            .respond_to_approval(id.clone(), result.clone())
            .await
        {
            self.requests
                .lock()
                .unwrap()
                .insert(id.to_string(), request);
            return Err(error);
        }
        let _ = self
            .events
            .send(json!({"method":"manager/requestsChanged","params":{}}));
        Ok(json!({"ok":true}))
    }
}
pub fn allowed(method: &str) -> bool {
    matches!(
        method,
        "thread/start"
            | "thread/goal/get"
            | "thread/goal/set"
            | "thread/goal/clear"
            | "thread/resume"
            | "thread/list"
            | "thread/read"
            | "thread/turns/list"
            | "thread/items/list"
            | "thread/name/set"
            | "thread/archive"
            | "thread/unarchive"
            | "thread/fork"
            | "turn/start"
            | "turn/steer"
            | "turn/interrupt"
            | "model/list"
            | "account/read"
            | "account/rateLimits/read"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_session_methods_are_exposed() {
        assert!(allowed("turn/start"));
        assert!(!allowed("command/exec"));
        assert!(!allowed("config/batchWrite"));
        assert!(!allowed("account/logout"));
    }
}
