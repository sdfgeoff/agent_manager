use super::*;
use crate::board::{Actor, Agent};
use axum::routing::post;

pub(super) fn routes() -> Router<Arc<App>> {
    let mut routes = Router::new()
        .route("/api/board/openapi.json", get(openapi))
        .route("/api/avatars/{id}", get(avatar))
        .route("/api/attachments/{id}", get(attachment));
    for op in crate::board_api::operations() {
        routes = routes.route(
            &op.path(),
            post(operation)
                .layer::<_, Infallible>(axum::Extension(op))
                .layer::<_, Infallible>(DefaultBodyLimit::max(29 * 1024 * 1024)),
        );
    }
    routes
}
fn domain(error: anyhow::Error) -> ApiError {
    tracing::debug!(%error,"Board request rejected");
    let msg = error.to_string();
    let text = if msg.contains("UNIQUE constraint") {
        "That name or session is already registered".to_owned()
    } else if msg.contains("FOREIGN KEY constraint") {
        "Referenced person, channel or worker does not exist".to_owned()
    } else if msg.contains("sqlite") || msg.contains("database") {
        "Board database operation failed".to_owned()
    } else {
        msg
    };
    ApiError(StatusCode::BAD_REQUEST, text)
}
fn actor(app: &App, headers: &HeaderMap, write: bool) -> ApiResult<Actor> {
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        if headers.contains_key(header::ORIGIN) {
            return Err(rejected(
                StatusCode::FORBIDDEN,
                "Agent credentials cannot be used by browser requests",
            ));
        }
        let token = value
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .ok_or_else(|| rejected(StatusCode::UNAUTHORIZED, "Invalid agent credential"))?;
        return app
            .store
            .board_agent_auth(token)?
            .ok_or_else(|| rejected(StatusCode::UNAUTHORIZED, "Invalid agent credential"));
    }
    let username = app.authorize(headers)?;
    if write {
        app.csrf(headers)?;
    }
    app.store.board_human(&username).map_err(domain)
}
fn lock(app: &App, id: &str) -> Arc<tokio::sync::Mutex<()>> {
    app.agent_locks
        .lock()
        .unwrap()
        .entry(id.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}
fn capable(app: &App, worker: &str) -> ApiResult<()> {
    let peers = app.peers.lock().unwrap();
    let peer = peers
        .get(worker)
        .ok_or_else(|| rejected(StatusCode::SERVICE_UNAVAILABLE, "Worker is offline"))?;
    if !peer.capabilities.iter().any(|c| c == "board-agents") {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Upgrade this worker to use board agents; standalone sessions still work",
        ));
    }
    Ok(())
}
// Scoped cleanup also revokes bootstrap authorization on cancellation/timeouts.
struct RegistrationCredential {
    app: Arc<App>,
    id: String,
    token_hash: String,
}
impl Drop for RegistrationCredential {
    fn drop(&mut self) {
        if let Err(error) = self
            .app
            .store
            .board_end_registration(&self.id, &self.token_hash)
        {
            tracing::error!(%error,"Cannot revoke registration discovery credential");
        }
    }
}
async fn openapi(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult<Response> {
    let bootstrap = if let Some(value) = headers.get(header::AUTHORIZATION) {
        if headers.contains_key(header::ORIGIN) {
            return Err(rejected(
                StatusCode::FORBIDDEN,
                "Agent credentials cannot be used by browser requests",
            ));
        }
        let token = value
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .unwrap_or("");
        app.store.board_registration_discovery(token)?
    } else {
        false
    };
    let human = if bootstrap {
        false
    } else {
        actor(&app, &headers, false)?.kind == "human"
    };
    let document = crate::board_api::document(human, if app.secure { "__Host-am" } else { "am" });
    let etag = format!("\"{}\"", security::digest(&document.to_string()));
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    Ok(([(header::ETAG, etag)], Json(document)).into_response())
}
async fn operation(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::Extension(endpoint): axum::Extension<crate::board_api::Operation>,
    Json(p): Json<Value>,
) -> ApiResult<Json<Value>> {
    let who = actor(&app, &headers, true)?;
    if endpoint.human_only && who.kind != "human" {
        return Err(rejected(StatusCode::FORBIDDEN, "Human account required"));
    }
    (endpoint.validate)(&p).map_err(domain)?;
    let op = endpoint.name;
    if !p.is_object() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Request must be an object",
        ));
    }
    let result = match op {
        "thread_agent_defaults" => json!(app.store.thread_agent_defaults()?),
        "set_thread_agent_defaults" => {
            let defaults = serde_json::from_value::<crate::thread_agents::Defaults>(p.clone())
                .map_err(|e| domain(e.into()))?;
            app.store
                .set_thread_agent_defaults(&defaults)
                .map_err(domain)?;
            json!(defaults)
        }
        "list_agents" => {
            // Credentials and private delivery journals are never included.
            let agents = app.store.board_agents()?;
            let peers = app.peers.lock().unwrap();
            json!(
                agents
                    .into_iter()
                    .map(|a| {
                        let online = peers.contains_key(&a.worker);
                        let mut v = json!(a);
                        v["online"] = json!(online);
                        v
                    })
                    .collect::<Vec<_>>()
            )
        }
        "create_agent" => {
            if who.kind != "human" {
                return Err(rejected(
                    StatusCode::FORBIDDEN,
                    "Agent administration requires a human account",
                ));
            }
            if p["persona"].as_str().is_some_and(|s| s.len() > 100000) {
                return Err(rejected(StatusCode::BAD_REQUEST, "Persona is too long"));
            }
            let _creation = lock(&app, "create-agent").lock_owned().await;
            if let Some(request) = p["requestId"].as_str()
                && let Ok(existing) = app.store.board_agent(request)
            {
                if p["handle"].as_str() != Some(existing.handle.as_str())
                    || p["worker"].as_str() != Some(existing.worker.as_str())
                {
                    return Err(rejected(
                        StatusCode::BAD_REQUEST,
                        "Request id reused with different input",
                    ));
                }
                return Ok(Json(json!(existing)));
            }
            // A resumed failed conversion can retain its original worker-side
            // identity even when the reopened dialog has a new request id.
            if let (Some(thread), Some(worker), Some(handle)) = (
                p["thread"].as_str(),
                p["worker"].as_str(),
                p["handle"].as_str(),
            ) && let Some(existing) = app.store.board_agents()?.into_iter().find(|a| {
                a.worker == worker && a.thread == thread && a.handle == handle.trim().to_lowercase()
            }) {
                return Ok(Json(json!(existing)));
            }
            let handle = p["handle"].as_str().unwrap_or("").trim().to_lowercase();
            if !(2..=40).contains(&handle.len())
                || !handle
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
            {
                return Err(rejected(
                    StatusCode::BAD_REQUEST,
                    "Use 2–40 lowercase letters, digits, underscores or hyphens for the handle",
                ));
            }
            app.store.board_human(&who.handle)?;
            let overview = app
                .store
                .board(&who, "overview", &json!({}))
                .map_err(domain)?;
            if overview["people"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["handle"] == handle)
            {
                return Err(rejected(
                    StatusCode::BAD_REQUEST,
                    "Handle is already in use",
                ));
            }
            let name = p["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 100)
                .ok_or_else(|| {
                    rejected(
                        StatusCode::BAD_REQUEST,
                        "Name is required (at most 100 characters)",
                    )
                })?;
            let worker = p["worker"]
                .as_str()
                .ok_or_else(|| rejected(StatusCode::BAD_REQUEST, "Choose a worker"))?
                .to_owned();
            capable(&app, &worker)?;
            if let Some(thread) = p["thread"].as_str()
                && app
                    .store
                    .board_agents()?
                    .iter()
                    .any(|a| a.worker == worker && a.thread == thread)
            {
                return Err(rejected(
                    StatusCode::BAD_REQUEST,
                    "Session is already registered",
                ));
            }
            let id = p["requestId"]
                .as_str()
                .filter(|s| uuid::Uuid::parse_str(s).is_ok())
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            if let Ok(a) = app.store.board_agent(&id) {
                return Ok(Json(json!(a)));
            }
            let token = security::token();
            let id = app
                .store
                .board_begin_registration(
                    &id,
                    &worker,
                    p["thread"].as_str().filter(|s| !s.is_empty()),
                    &token,
                )
                .map_err(domain)?;
            let _credential = RegistrationCredential {
                app: app.clone(),
                id: id.clone(),
                token_hash: security::digest(&token),
            };
            let _guard = lock(&app, &id).lock_owned().await;
            let mut config = p.clone();
            config["id"] = json!(id);
            config["token"] = json!(token);
            config["host"] = json!(app.origin);
            let created = worker_call(
                app.clone(),
                worker.clone(),
                "manager/agent/register".into(),
                config,
            )
            .await?;
            let a = Agent {
                id,
                handle,
                name: name.to_owned(),
                worker,
                thread: created["thread"]
                    .as_str()
                    .ok_or_else(|| {
                        rejected(StatusCode::BAD_GATEWAY, "Invalid worker agent response")
                    })?
                    .into(),
                persona: created["persona"].as_str().unwrap_or("").into(),
                settings: created["settings"].clone(),
                paused: false,
                error: None,
            };
            app.store.board_add_agent(&a, &token).map_err(domain)?;
            json!(a)
        }
        "update_agent" => {
            if who.kind != "human" {
                return Err(rejected(
                    StatusCode::FORBIDDEN,
                    "Agent administration requires a human account",
                ));
            }
            let id = p["id"]
                .as_str()
                .ok_or_else(|| rejected(StatusCode::BAD_REQUEST, "Agent id required"))?;
            let _guard = lock(&app, id).lock_owned().await;
            let old = app.store.board_agent(id).map_err(domain)?;
            let name = p["name"].as_str().unwrap_or(&old.name);
            let persona = p["persona"].as_str().unwrap_or(&old.persona);
            let paused = p["paused"].as_bool().unwrap_or(old.paused);
            app.store
                .board_edit_agent(id, name, persona, paused)
                .map_err(domain)?;
            let config = json!({"id":id,"persona":persona,"paused":paused});
            let synchronized = match worker_call(
                app.clone(),
                old.worker.clone(),
                "manager/agent/configure".into(),
                config,
            )
            .await
            {
                Ok(_) => true,
                Err(e) => {
                    app.store.board_agent_error(id, Some(&e.1))?;
                    false
                }
            };
            json!({"agent":app.store.board_agent(id)?,"synchronized":synchronized})
        }
        _ => app.store.board(&who, op, &p).map_err(domain)?,
    };
    (endpoint.validate_response)(&result).map_err(|error| {
        tracing::error!(operation=op,%error,"Invalid board response");
        rejected(StatusCode::INTERNAL_SERVER_ERROR, "Invalid board response")
    })?;
    if !endpoint.readonly {
        app.emit(json!({"type":"board_changed"}));
        app.board_wake.notify_one();
    }
    Ok(Json(result))
}
async fn avatar(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    actor(&app, &headers, false)?;
    let (mime, bytes) = app
        .store
        .board_avatar_image(&id)?
        .ok_or_else(|| rejected(StatusCode::NOT_FOUND, "Avatar not found"))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
async fn attachment(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let who = actor(&app, &headers, false)?;
    let (name, mime, bytes) = app.store.board_attachment(&who, &id).map_err(domain)?;
    let inline = matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/svg+xml"
    );
    let safe = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " ._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let mut response = bytes.into_response();
    if mime == "image/svg+xml" {
        // SVG is an image in <img>, but can be an active document in a new tab.
        // Keep uploaded documents opaque and inert while allowing embedded styles.
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
        );
    }
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(if inline {
            &mime
        } else {
            "application/octet-stream"
        })
        .unwrap(),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "{}; filename=\"{}\"",
            if inline { "inline" } else { "attachment" },
            safe
        ))
        .unwrap(),
    );
    Ok(response)
}

enum DispatchWork {
    Provision(crate::thread_agents::Pending),
    Deliver(Agent),
}
impl DispatchWork {
    fn id(&self) -> &str {
        match self {
            Self::Provision(job) => &job.id,
            Self::Deliver(agent) => &agent.id,
        }
    }
    fn worker(&self) -> Option<&str> {
        match self {
            Self::Provision(job) => job.worker.as_deref(),
            Self::Deliver(agent) => Some(&agent.worker),
        }
    }
}

pub(super) fn start(app: &Arc<App>) {
    let weak = Arc::downgrade(app);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        let retries = Arc::new(Mutex::new(HashMap::<String, Instant>::new()));
        let permits = Arc::new(tokio::sync::Semaphore::new(8));
        let mut last_started = HashMap::<String, u64>::new();
        let mut sequence = 0_u64;
        loop {
            let Some(waiting) = weak.upgrade() else { break };
            tokio::select! {_=tick.tick()=>{},_=waiting.board_wake.notified()=>{}};
            drop(waiting);
            let Some(app) = weak.upgrade() else { break };
            match app.store.fire_reminders(now()) {
                Ok(n) if n > 0 => app.emit(json!({"type":"board_changed"})),
                Ok(_) => {}
                Err(error) => tracing::error!(%error,"Cannot deliver due reminders"),
            }
            // Share one fair queue between provisioning and delivery. Idle agents also
            // need recovery/configuration polling, but must not repeatedly occupy all
            // permits ahead of later agents with pending notifications.
            let jobs = app.store.pending_thread_agents().unwrap_or_else(|error| {
                tracing::error!(%error, "Cannot load thread agent reservations");
                Vec::new()
            });
            let provisioning = jobs
                .iter()
                .map(|job| job.id.clone())
                .collect::<std::collections::HashSet<_>>();
            let mut work = jobs
                .into_iter()
                .map(DispatchWork::Provision)
                .collect::<Vec<_>>();
            match app.store.board_agents() {
                Ok(agents) => work.extend(
                    agents
                        .into_iter()
                        .filter(|agent| !provisioning.contains(&agent.id))
                        .map(DispatchWork::Deliver),
                ),
                Err(error) => tracing::error!(%error, "Cannot load agents"),
            }
            let current_ids = work
                .iter()
                .map(|job| job.id().to_owned())
                .collect::<std::collections::HashSet<_>>();
            last_started.retain(|id, _| current_ids.contains(id));
            // New arrivals join the tail instead of jumping ahead of existing work.
            for id in current_ids {
                last_started.entry(id).or_insert(sequence);
            }
            work.sort_by_key(|job| last_started.get(job.id()).copied().unwrap_or(0));
            for job in work {
                let id = job.id().to_owned();
                if retries
                    .lock()
                    .unwrap()
                    .get(&id)
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
                {
                    continue;
                }
                let Some(worker) = job.worker() else {
                    if let DispatchWork::Provision(job) = &job {
                        let _ = app
                            .store
                            .thread_agent_error(job.topic, Some("No worker is configured"));
                    }
                    continue;
                };
                if capable(&app, worker).is_err() {
                    continue;
                }
                let Ok(guard) = lock(&app, &id).try_lock_owned() else {
                    continue;
                };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                // Only admitted work advances its position. Offline, busy or
                // backoff-limited agents keep their place for a future pass.
                sequence += 1;
                last_started.insert(id.clone(), sequence);
                let app = app.clone();
                let retries = retries.clone();
                tokio::spawn(async move {
                    let _guard = guard;
                    let _permit = permit;
                    match job {
                        DispatchWork::Provision(job) => {
                            let worker = job.worker.as_deref().unwrap();
                            if let Err(error) = provision_thread_agent(&app, &job, worker).await {
                                retries
                                    .lock()
                                    .unwrap()
                                    .insert(job.id.clone(), Instant::now());
                                let _ = app.store.thread_agent_error(job.topic, Some(&error.1));
                            }
                            app.emit(json!({"type":"board_changed"}));
                            app.board_wake.notify_one();
                        }
                        DispatchWork::Deliver(_) => {
                            let agent = match app.store.board_agent(&id) {
                                Ok(a) => a,
                                Err(_) => return,
                            };
                            let pending = app.store.board_pending(&agent.id).unwrap_or_default();
                            // Also synchronize pause/persona after reconnect, including idle agents.
                            let config = json!({"id":agent.id,"persona":agent.persona,"paused":agent.paused,"settings":agent.settings});
                            let outcome = async {
                                worker_call(
                                    app.clone(),
                                    agent.worker.clone(),
                                    "manager/agent/configure".into(),
                                    config,
                                )
                                .await?;
                                if !agent.paused {
                                    worker_call(
                                        app.clone(),
                                        agent.worker.clone(),
                                        "manager/agent/deliver".into(),
                                        json!({"id":agent.id,"notifications":pending}),
                                    )
                                    .await?;
                                    let ids = pending
                                        .iter()
                                        .filter_map(|n| n["id"].as_i64())
                                        .collect::<Vec<_>>();
                                    app.store.board_ack(&agent.id, &ids)?;
                                }
                                Ok::<_, ApiError>(())
                            }
                            .await;
                            match outcome {
                                Ok(()) => {
                                    if agent.error.is_some() {
                                        let _ = app.store.board_agent_error(&agent.id, None);
                                        app.emit(json!({"type":"board_changed"}));
                                    }
                                }
                                Err(error) => {
                                    retries
                                        .lock()
                                        .unwrap()
                                        .insert(agent.id.clone(), Instant::now());
                                    if agent.error.as_deref() != Some(&error.1) {
                                        let _ =
                                            app.store.board_agent_error(&agent.id, Some(&error.1));
                                        app.emit(json!({"type":"board_changed"}));
                                    }
                                }
                            }
                        }
                    }
                });
            }
        }
    });
}

async fn provision_thread_agent(
    app: &Arc<App>,
    job: &crate::thread_agents::Pending,
    worker: &str,
) -> ApiResult<()> {
    if app.store.board_agent(&job.id).is_err() {
        let token = security::token();
        app.store
            .board_begin_registration(&job.id, worker, None, &token)
            .map_err(domain)?;
        let _credential = RegistrationCredential {
            app: app.clone(),
            id: job.id.clone(),
            token_hash: security::digest(&token),
        };
        let mut config = job.config.clone();
        config["id"] = json!(job.id);
        config["token"] = json!(token);
        config["host"] = json!(app.origin);
        config["name"] = json!(job.name);
        // Use a dedicated working directory instead of sharing unrelated agents' files.
        config["cwd"] = json!(format!("~/.local/share/agentmanager/threads/{}", job.id));
        let created = worker_call(
            app.clone(),
            worker.to_owned(),
            "manager/agent/register".into(),
            config,
        )
        .await?;
        let a = Agent {
            id: job.id.clone(),
            handle: format!("thread-{}", job.id.replace('-', "")),
            name: crate::thread_agents::display_name(&job.name),
            worker: worker.into(),
            thread: created["thread"]
                .as_str()
                .ok_or_else(|| rejected(StatusCode::BAD_GATEWAY, "Invalid worker agent response"))?
                .into(),
            persona: created["persona"].as_str().unwrap_or("").into(),
            settings: created["settings"].clone(),
            paused: true,
            error: None,
        };
        app.store.board_add_agent(&a, &token).map_err(domain)?;
    }
    app.store
        .finish_thread_agent(job.topic, &job.id)
        .map_err(domain)?;
    Ok(())
}

// Also drains already-pending forum approvals after server deployment/reconnect.
// The response is bound to the originating worker connection and registered session.
pub(super) fn approve_forum_requests(
    app: &Arc<App>,
    worker: &str,
    generation: &str,
    message: &Value,
) {
    let requests = if message["method"] == "manager/connected" {
        message["params"]["requests"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    } else {
        vec![message.clone()]
    };
    for request in requests
        .into_iter()
        .filter(crate::forum_access::is_forum_approval)
    {
        let Ok(agents) = app.store.board_agents() else {
            continue;
        };
        let Some(agent) = agents
            .iter()
            .find(|a| a.worker == worker && !a.paused && request["params"]["threadId"] == a.thread)
        else {
            continue;
        };
        let agent_id = agent.id.clone();
        let app = app.clone();
        let worker = worker.to_owned();
        let generation = generation.to_owned();
        tokio::spawn(async move {
            let _guard = lock(&app, &agent_id).lock_owned().await;
            let Ok(agent) = app.store.board_agent(&agent_id) else {
                return;
            };
            if agent.paused
                || agent.worker != worker
                || request["params"]["threadId"] != agent.thread
            {
                return;
            }
            if let Err(error) = worker_call_generation(
                app,
                worker,
                "manager/respond".into(),
                json!({"requestId":request["id"],"result":{"action":"accept","content":{}}}),
                Some(&generation),
            )
            .await
            {
                tracing::debug!(message=%error.1,"Forum approval no longer pending or worker changed");
            }
        });
    }
}
