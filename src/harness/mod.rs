//! Portable harness boundary. The worker owns persistence and delivery; adapters
//! own process/protocol details. `compat` is the old browser wire vocabulary.
pub mod codex;
mod codex_images;
pub mod compat;
use anyhow::{Result, bail};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub harness: String,
    pub id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub id: String,
    pub name: String,
    pub persistent_sessions: bool,
    pub steering: bool,
    pub approvals: bool,
    pub history: bool,
    pub goals: bool,
    pub token_usage: bool,
    pub mcp: bool,
    #[serde(default)]
    pub session_images: bool,
    pub sandbox_modes: Vec<String>,
    pub approval_policies: Vec<String>,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    /// The model catalogue supplies the effort choices for this harness.
    #[serde(default)]
    pub model_reasoning_efforts: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    ListModels,
    CreateSession,
    ResumeSession,
    ReadSession,
    ListSessions,
    ReadTurns,
    ReadItems,
    RenameSession,
    ArchiveSession,
    UnarchiveSession,
    ForkSession,
    UnloadSession,
    InjectContext,
    StartTurn,
    SteerTurn,
    InterruptTurn,
    GetGoal,
    SetGoal,
    ClearGoal,
    ReadAccount,
    ReadRateLimits,
}
impl Operation {
    pub fn check(self, c: &Capabilities) -> Result<()> {
        let supported = match self {
            Self::SteerTurn => c.steering,
            Self::GetGoal | Self::SetGoal | Self::ClearGoal => c.goals,
            Self::ReadTurns | Self::ReadItems => c.history,
            Self::ResumeSession => c.persistent_sessions,
            _ => true,
        };
        if !supported {
            bail!("Operation {self:?} is not supported by {}", c.name);
        }
        Ok(())
    }
}
/// The stable v1 records are documented in docs/harnesses.md. Backend extensions
/// live in `config`; adapter-native RPC methods never cross this boundary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub operation: Operation,
    #[serde(default)]
    pub session: Option<SessionRef>,
    #[serde(default = "empty")]
    pub params: Value,
}
fn empty() -> Value {
    serde_json::json!({})
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ApprovalKind {
    Command,
    FileChange,
    Question,
    Extension(String),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    TurnAccepted {
        session: String,
        turn: Value,
    },
    TurnStarted {
        session: String,
        turn: Value,
    },
    TurnCompleted {
        session: String,
        turn: Value,
    },
    ApprovalRequested {
        id: Value,
        kind: ApprovalKind,
        details: Value,
    },
    ItemUpdated {
        phase: String,
        details: Value,
    },
    TextDelta {
        details: Value,
    },
    UsageUpdated {
        details: Value,
    },
    SessionRenamed {
        details: Value,
    },
    Exited,
    /// Informational extensions do not drive delivery or completion state.
    Notice {
        name: String,
        details: Value,
    },
}
pub type Observer = Arc<dyn Fn(Event) + Send + Sync>;

pub trait Harness: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn alive(&self) -> bool;
    fn execute(self: Arc<Self>, request: Request) -> BoxFuture<'static, Result<Value>>;
    fn respond_to_approval(
        self: Arc<Self>,
        id: Value,
        response: Value,
    ) -> BoxFuture<'static, Result<()>>;
    /// Return adapter configuration for a required worker-local board MCP server.
    fn with_board_tools(&self, config: Value, command: &str, args: &[String]) -> Result<Value>;
    fn import_instructions(&self, session: &Value) -> Result<String>;
    /// Optional native history acceleration. No other adapter reads Codex files.
    fn local_messages(&self, path: &std::path::Path) -> Result<Vec<Value>>;
    /// Recover retained image bytes for a history item. No caller-supplied paths.
    fn session_images(&self, _session: &Value, _item: &str) -> Result<Value> {
        bail!("Recorded session images are not supported by this harness")
    }
}
