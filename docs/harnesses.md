# Harness interface v1

The worker runtime owns agent identity, delivery acceptance, pause/recovery,
shared session metadata, search indexes and usage records. A harness adapter owns
its subprocess/SDK, native protocol, required-tool configuration and native file
formats. Codex is the first production adapter. The in-memory adapter in
`tests/harness.rs` demonstrates the boundary without a Codex process or files;
it is a contract fixture, not another supported inference engine.

```mermaid
flowchart LR
  UI[Browser session views] --> RPC[Server authenticated RPC]
  RPC --> WR[Worker runtime and agent journal]
  WR --> H[Harness trait: typed operations and events]
  H --> C[Codex adapter]
  H -. future adapter .-> O[Other harness]
  C --> P[Codex app-server]
```

## Implementing an adapter

Implement `harness::Harness`, then select it through `Runtime::spawn_with` in the
worker startup path (`worker::run_with` accepts the restart factory). One runtime hosts one adapter. `worker::connection` and the
agent manager take `Arc<Runtime>`, not a concrete harness. The current CLI selects
Codex with `--codex <executable>`; adding a production backend also requires its
startup/CLI registration. No production non-Codex backend is bundled yet.

The object-safe trait uses boxed asynchronous futures. Its main request is
`Request { operation: Operation, session: Option<SessionRef>, params: Value }`.
Operations cover models, session creation/resumption/discovery/history/naming,
turn start/steering/interruption, and optional goals/account information. Internal
context injection and unloading are not public browser operations. Responses use
the common records below. There is no unrestricted native-RPC escape hatch.
`respond_to_approval(id, response)` handles approvals and structured interactive
responses separately from ordinary turn input.

Adapters receive an observer when spawned. Call it synchronously in native event
order; the runtime updates its journal/state before broadcasting to the browser.
Emit `TurnAccepted` **before resolving a successful start request**, and emit
`TurnCompleted` for completion/interruption/failure with the matching turn ID.
A turn that completes before its start future resolves must stay completed.
Do not replay interrupted work or allocate a new conversation on failed resume.
An adapter's completion event must mean the native turn ended, not merely that
input was accepted. Callbacks must not require re-entering the adapter.

Event variants cover turn acceptance/start/completion, item updates, text deltas,
approval requests (command, file change, question or an extension), usage, session
renaming and exit. Diagnostic notices are extensions. `with_board_tools` maps the
required local MCP server to the backend's own configuration, preserving other
configuration. `import_instructions` and `local_messages` contain native-file
knowledge; another backend can decline local-file indexing and use history pages.
The optional `sessionImages` capability and `session_images` adapter hook recover
retained images for a session history item. The worker's read-only
`manager/session/images` request accepts `threadId` and `itemId`, resolves session
metadata through the adapter, then calls the hook off the async executor. It does
not accept a filesystem path, resume a session or start inference. Responses contain
up to four bounded raster data URLs. Existing workers omit this capability; the UI
still renders embedded image content but doesn't issue recovery requests to them.

## Common records and compatibility

V1 deliberately retains the existing browser's thread/turn/item record vocabulary.
These are an AgentManager contract, not permission to forward arbitrary native
protocol messages. New adapters translate their own records to this contract.
Rich records are JSON so extra tool/status details can be carried without losing
information. The operation and event envelopes and session references are typed;
backend-specific `config` fields remain explicitly adapter-owned.

| Operation | Common request fields | Common response |
| --- | --- | --- |
| Create/resume/read session | `cwd`, `developerInstructions`, `model`, `sandbox`, `approvalPolicy`, `reasoningEffort`, `config`; resume/read use `SessionRef` | `{thread:{id,cwd,name,preview,updatedAt}, model?, approvalPolicy?, sandbox?:{type}, reasoningEffort?}` |
| List models | Optional pagination | `{data:[{id,displayName,...}],nextCursor?}` |
| List sessions | `cursor`, `limit`, `archived` | `{data:[session metadata],nextCursor}` |
| Read turns/items | `cursor`, `limit`, `sortDirection`; items may include `itemsView` | `{data:[turns or items],nextCursor}` |
| Start/steer turn | `input:[{type:"text",text}]`, optional `expectedTurnId` | `{turn:{id,...}}` (steer may return an acceptance record) |
| Interrupt turn | `turnId` | Success or explicit failure |
| Approval response | Opaque request ID and response; command/file decisions include `accept`, `acceptForSession`, `decline`, `cancel` when supported | Success or explicit failure |
| Goals | Optional; `objective`, `status`, `tokenBudget` | `{goal:...}` |

History items use `userMessage`, `agentMessage`, `commandExecution`, `fileChange`,
`reasoning` or descriptive tool/extension types, with stable item IDs. Chat items
provide `text` or `content`; tool items preserve their structured details. Turn
and item events carry `threadId`, `turnId` and `item` as appropriate. Usage events,
when supported, provide cumulative/last token counts in the ledger's documented
categories; an adapter must establish those semantics before advertising usage.
Unsupported/unknown usage is not a zero-cost or zero-token result.

`harness::compat` translates existing RPC names and typed requests into this
boundary. The browser's `harness.js` selects typed requests only after a worker
advertises its harness. Existing workers keep their original RPC path. The
server translates typed calls before its settings-persistence guard, so changes
to a registered agent's persona/model/settings survive later notification turns.
The worker runs both spellings through the same pause, archive and goal guards.
`manager/respond` remains an alias for old clients; new clients use
`manager/respond_to_approval`. `manager/harness` describes the adapter and
`manager/harness/call` accepts a serialized `Request`.

Native subprocess RPC framing, handshake, source-kind filters, Codex MCP overlays,
approval IDs and rollout parsing are confined to `harness/codex.rs`. The source
alias `codex::Codex` points to the runtime for older Rust integrations.

## Capabilities and permissions

Capabilities describe persistent sessions, steering, history, approvals, native
goals, MCP and token usage, plus supported sandbox modes, approval policies and
reasoning efforts. A request for an unsupported feature or execution setting
fails explicitly. The browser displays advertised execution choices and disables
live steering when absent. Optional features are not advertised as worker
capabilities when the adapter lacks them. Board agents require persistence and
MCP; an adapter must also implement safe unload/resume and context injection.

For a non-steering backend, notifications received during a turn remain
unacknowledged at the server and are retried after the turn; the active turn is
not interrupted to simulate steering. Existing stable-ID deduplication remains
bounded and does not provide exactly-once side effects.

This interface does not grant agent administration privileges or change OS
isolation. Adapters must truthfully implement advertised execution restrictions;
labels are not an enforcement mechanism. Unknown native permissions must not be
silently mapped to weaker settings. Human/agent API authorization is unchanged.

## Durable identity and rollout

A session is identified by `{harness, id}`; the native ID is opaque. Worker-local
agent records store the harness with that ID. Legacy records default to Codex.
A sibling `*.harness.json` marker prevents using an existing catalogue/journal
with a different adapter, and validation happens before starting that adapter.
Keep this marker with the existing credential, catalogue, agent journal and
backend home. Cross-harness migration must be an explicit separate operation;
there is no automatic conversation replacement.

Server/frontend updates are compatible with older workers. The new adapter
runtime only becomes active when a worker binary is updated and restarted.
Server releases do not restart workers. Use isolated fixtures to test upgrades;
do not interrupt active production sessions to validate this layer.
