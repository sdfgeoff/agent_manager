#[path = "../src/test_support.rs"]
mod test_support;
use agentmanager::{
    Wire, security,
    server::{App, router},
    store::Store,
};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

struct Server {
    url: String,
    client: Client,
    app: Arc<App>,
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}

#[tokio::test]
async fn cad_importer_assets_allow_runtime_bindings_only_in_the_isolated_worker() {
    let server = Server::new().await;
    let page = server.client.get(&server.url).send().await.unwrap();
    let policy = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(!policy.contains("'unsafe-eval'"));
    assert!(!policy.contains("'unsafe-inline'"));
    let assets = std::fs::read_dir("web/dist/assets")
        .unwrap()
        .map(|p| p.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let worker = assets
        .iter()
        .find(|p| p.starts_with("stepWorker-"))
        .unwrap();
    let response = server
        .client
        .get(format!("{}/assets/{worker}", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let worker_policy = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(worker_policy.contains("'unsafe-eval'"));
    assert!(worker_policy.contains("default-src 'none'"));
    let wasm = assets.iter().find(|p| p.ends_with(".wasm")).unwrap();
    let response = server
        .client
        .get(format!("{}/assets/{wasm}", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "application/wasm");
    for name in [
        "NOTICE.txt",
        "license.occt.txt",
        "license.occt-import-js.txt",
    ] {
        let response = server
            .client
            .get(format!("{}/cad-importer/{name}", server.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
    }
}

#[tokio::test]
async fn presence_is_self_only_aggregates_devices_and_drops_revoked_sessions() {
    let server = Server::new().await;
    let endpoint = format!("{}/api/presence", server.url);
    assert_eq!(
        server.client.get(&endpoint).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let cookie1 = server.login().await;
    let cookie2 = server.login().await;
    let tab1 = uuid::Uuid::new_v4().to_string();
    let tab2 = uuid::Uuid::new_v4().to_string();
    let post = |cookie: &str, body: Value| {
        server
            .client
            .post(&endpoint)
            .header("Cookie", cookie)
            .header("Origin", &server.url)
            .header("X-Agentmanager", "1")
            .json(&body)
    };
    assert_eq!(
        server
            .client
            .post(&endpoint)
            .header("Cookie", &cookie1)
            .json(&json!({"client":tab1,"active":true}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(
            &cookie1,
            json!({"client":tab1,"active":true,"username":"someone_else"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for (cookie, tab, active) in [(&cookie1, &tab1, true), (&cookie2, &tab2, false)] {
        assert_eq!(
            post(cookie, json!({"client":tab,"active":active}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let read = || {
        server
            .client
            .get(&endpoint)
            .header("Cookie", &cookie2)
            .send()
    };
    let value: Value = read().await.unwrap().json().await.unwrap();
    assert_eq!(value["actors"]["human:admin"], "active");
    assert_eq!(
        value.as_object().unwrap().len(),
        1,
        "no credentials or last-seen history exposed"
    );
    post(&cookie1, json!({"client":tab1,"active":false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let value: Value = read().await.unwrap().json().await.unwrap();
    assert_eq!(value["actors"]["human:admin"], "away");
    post(&cookie1, json!({"client":tab1,"active":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    server
        .client
        .post(format!("{}/api/logout", server.url))
        .header("Cookie", &cookie1)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let value: Value = read().await.unwrap().json().await.unwrap();
    assert_eq!(
        value["actors"]["human:admin"], "away",
        "other logged-in device remains present"
    );
    server
        .app
        .store
        .set_user_password(
            "admin",
            &security::hash_password("changed presence password").unwrap(),
        )
        .unwrap();
    let cookie3 = server.login_as("admin", "changed presence password").await;
    let value: Value = server
        .client
        .get(&endpoint)
        .header("Cookie", cookie3)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        value["actors"].get("human:admin").is_none(),
        "old heartbeat cannot survive password rotation"
    );
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn new() -> Self {
        Self::with_deployment(None).await
    }
    async fn with_deployment(deployment: Option<agentmanager::webhook::Deployment>) -> Self {
        let dir = test_support::tempdir();
        let store = Store::open(dir.path()).unwrap();
        store
            .set_password(&security::hash_password("test password long enough").unwrap())
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = App::with_deployment(store, &url, deployment).unwrap();
        let routes = router(app.clone());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            url,
            client: Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            app,
            _dir: dir,
            task,
        }
    }
    async fn login(&self) -> String {
        self.login_as("admin", "test password long enough").await
    }
    async fn login_as(&self, username: &str, password: &str) -> String {
        let reply = self
            .client
            .post(format!("{}/api/login", self.url))
            .header("Origin", &self.url)
            .header("X-Agentmanager", "1")
            .json(&json!({"username":username,"password":password}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        reply.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .into()
    }
    async fn worker(&self) -> (String, String) {
        let key = self.app.store.enrollment().unwrap();
        self.app.store.enroll(&key, "test worker").unwrap()
    }
}

#[tokio::test]
async fn separate_accounts_share_workers_and_password_resets_only_revoke_that_user() {
    let server = Server::new().await;
    let management = Store::open(server._dir.path()).unwrap();
    management
        .set_user_password(
            "alice",
            &security::hash_password("alice test password").unwrap(),
        )
        .unwrap();
    let admin = server.login().await;
    let alice = server.login_as(" ALICE ", "alice test password").await;
    let (worker, _) = server.worker().await;
    for cookie in [&admin, &alice] {
        let response = server
            .client
            .get(format!("{}/api/workers", server.url))
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()[0]["id"], worker);
    }
    let me = server
        .client
        .get(format!("{}/api/me", server.url))
        .header("Cookie", &alice)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(me["username"], "alice");
    management
        .set_user_password(
            "alice",
            &security::hash_password("replacement password").unwrap(),
        )
        .unwrap();
    assert_eq!(
        server
            .client
            .get(format!("{}/api/me", server.url))
            .header("Cookie", &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server
            .client
            .get(format!("{}/api/me", server.url))
            .header("Cookie", &admin)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let new_alice = server.login_as("alice", "replacement password").await;
    server.app.store.remove_user("alice").unwrap();
    assert_eq!(
        server
            .client
            .get(format!("{}/api/workers", server.url))
            .header("Cookie", new_alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(server.app.store.worker_exists(&worker).unwrap());
}

#[tokio::test]
async fn deployment_only_accepts_signed_stable_release_events_for_this_repository() {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let secret = b"test-only-webhook-secret-long-enough";
    let (deployment, mut notifications) =
        agentmanager::webhook::Deployment::new("sdfgeoff/agent_manager".into(), secret.to_vec())
            .unwrap();
    let server = Server::with_deployment(Some(deployment)).await;
    let payload = json!({"action":"published","repository":{"full_name":"sdfgeoff/agent_manager"},"release":{"tag_name":"v0.2.0","draft":false,"prerelease":false}});
    let sign = |body: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    };
    let body = serde_json::to_vec(&payload).unwrap();
    let endpoint = format!("{}/api/deploy/webhook", server.url);
    let unsigned = server
        .client
        .post(&endpoint)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    let signature = sign(&body);
    let mut other = payload.clone();
    other["repository"]["full_name"] = json!("someone/else");
    let other = serde_json::to_vec(&other).unwrap();
    let forged = server
        .client
        .post(&endpoint)
        .header("X-GitHub-Event", "release")
        .header("X-Hub-Signature-256", &signature)
        .body(other.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);
    let wrong_repo = server
        .client
        .post(&endpoint)
        .header("X-GitHub-Event", "release")
        .header("X-Hub-Signature-256", sign(&other))
        .body(other)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_repo.status(), StatusCode::FORBIDDEN);
    assert!(notifications.try_recv().is_err());
    let valid = server
        .client
        .post(&endpoint)
        .header("X-GitHub-Event", "release")
        .header("X-Hub-Signature-256", signature)
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::ACCEPTED);
    notifications.try_recv().unwrap();
    let body = serde_json::to_vec(&json!({"zen":"test ping"})).unwrap();
    assert_eq!(
        server
            .client
            .post(endpoint)
            .header("X-GitHub-Event", "ping")
            .header("X-Hub-Signature-256", sign(&body))
            .body(body)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(notifications.try_recv().is_err());
}

#[tokio::test]
async fn invalid_logins_do_not_reveal_whether_a_username_exists() {
    let server = Server::new().await;
    let mut errors = Vec::new();
    for (index, username) in ["admin", "unknown", "bad name"].into_iter().enumerate() {
        let response = server
            .client
            .post(format!("{}/api/login", server.url))
            .header("Origin", &server.url)
            .header("X-Agentmanager", "1")
            .header("X-Forwarded-For", format!("192.0.2.{}", index + 1))
            .json(&json!({"username":username,"password":"an incorrect password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        errors.push(response.json::<Value>().await.unwrap());
    }
    assert!(errors.windows(2).all(|e| e[0] == e[1]));
}

#[tokio::test]
async fn browser_authentication_csrf_logout_and_headers() {
    let server = Server::new().await;
    let public = server.client.get(&server.url).send().await.unwrap();
    assert_eq!(public.status(), StatusCode::OK);
    assert!(
        public.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert_eq!(
        server
            .client
            .get(format!("{}/api/workers", server.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let denied = server
        .client
        .post(format!("{}/api/login", server.url))
        .header("Origin", "https://attacker.example")
        .header("X-Agentmanager", "1")
        .json(&json!({"username":"admin","password":"test password long enough"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let wrong = server
        .client
        .post(format!("{}/api/login", server.url))
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .json(&json!({"username":"admin","password":"wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cookie = server.login().await;
    let enrollment = server
        .client
        .post(format!("{}/api/enrollment", server.url))
        .header("Cookie", &cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(enrollment.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        server
            .client
            .get(format!("{}/api/workers", server.url))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let logout = server
        .client
        .post(format!("{}/api/logout", server.url))
        .header("Cookie", &cookie)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    assert_eq!(
        server
            .client
            .get(format!("{}/api/workers", server.url))
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn registration_cannot_be_replayed_and_browser_cookie_cannot_authenticate_a_worker() {
    let server = Server::new().await;
    let cookie = server.login().await;
    let reply = server
        .client
        .post(format!("{}/api/enrollment", server.url))
        .header("Cookie", &cookie)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .send()
        .await
        .unwrap();
    let key = reply.json::<Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let payload = json!({"key":key,"name":"laptop"});
    assert_eq!(
        server
            .client
            .post(format!("{}/api/enroll", server.url))
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        server
            .client
            .post(format!("{}/api/enroll", server.url))
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let ws = server.url.replacen("http:", "ws:", 1) + "/api/worker";
    let mut request = ws.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Cookie", cookie.parse().unwrap());
    assert!(connect_async(request).await.is_err());
}

#[tokio::test]
async fn worker_versions_are_reported_live_remembered_offline_and_optional_for_old_workers() {
    let server = Server::new().await;
    let cookie = server.login().await;
    let (worker, credential) = server.worker().await;
    let url = server.url.replacen("http:", "ws:", 1) + "/api/worker";
    let mut request = url.clone().into_client_request().unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    socket.send(Message::Text(json!({"type":"event","message":{"method":"manager/connected","params":{"alive":true,"workerVersion":"0.2.2"}}}).to_string().into())).await.unwrap();
    let fetch = || {
        server
            .client
            .get(format!("{}/api/workers", server.url))
            .header("Cookie", &cookie)
    };
    let online = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rows = fetch().send().await.unwrap().json::<Value>().await.unwrap();
            if rows[0]["workerVersion"] == "0.2.2" {
                break rows;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(online[0]["id"], worker);
    assert_eq!(online[0]["online"], true);
    socket.close(None).await.unwrap();
    let offline = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rows = fetch().send().await.unwrap().json::<Value>().await.unwrap();
            if rows[0]["online"] == false {
                break rows;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(offline[0]["workerVersion"], "0.2.2");
    assert_eq!(
        Store::open(server._dir.path()).unwrap().workers().unwrap()[0]
            .version
            .as_deref(),
        Some("0.2.2")
    );
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    let (mut legacy, _) = connect_async(request).await.unwrap();
    legacy
        .send(Message::Text(
            r#"{"type":"event","message":{"method":"manager/connected","params":{"alive":true}}}"#
                .into(),
        ))
        .await
        .unwrap();
    let rows = fetch().send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(rows[0]["online"], true);
    assert!(rows[0]["workerVersion"].is_null());
    legacy.send(Message::Text(json!({"type":"event","message":{"method":"manager/connected","params":{"workerVersion":"<invalid>"}}}).to_string().into())).await.unwrap();
    let rows = fetch().send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(rows[0]["online"], true);
    assert!(rows[0]["workerVersion"].is_null());
    legacy.close(None).await.unwrap();
}

#[tokio::test]
async fn newer_server_accepts_original_worker_packets_without_a_version_handshake() {
    let server = Server::new().await;
    let cookie = server.login().await;
    let (worker, credential) = server.worker().await;
    let mut request = (server.url.replacen("http:", "ws:", 1) + "/api/worker")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    // Frozen packet shapes, intentionally independent of the current Wire enum.
    // Legacy workers do not send a protocol version or capabilities handshake.
    socket.send(Message::Text(r#"{"type":"event","message":{"method":"manager/connected","params":{"alive":true,"active":{},"requests":[]}}}"#.into())).await.unwrap();
    for (method, legacy_result) in [
        (
            "manager/status",
            json!({"alive":true,"active":{},"requests":[]}),
        ),
        ("manager/list", json!({"data":[],"nextCursor":null})),
    ] {
        let request = server
            .client
            .post(format!("{}/api/workers/{worker}/rpc", server.url))
            .header("Cookie", &cookie)
            .header("Origin", &server.url)
            .header("X-Agentmanager", "1")
            .json(&json!({"method":method,"params":{}}));
        let http = tokio::spawn(async move { request.send().await.unwrap() });
        let message = tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let packet: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(packet["type"], "request");
        assert_eq!(packet["method"], method);
        assert_eq!(packet["params"], json!({}));
        // Omitted optional error and additional envelope fields are both accepted.
        let reply = json!({"type":"response","id":packet["id"],"result":legacy_result,"extra_metadata":"ignored"});
        socket
            .send(Message::Text(reply.to_string().into()))
            .await
            .unwrap();
        let response = http.await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), legacy_result);
    }
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn rpc_routes_to_worker_and_revocation_disconnects_it() {
    let server = Server::new().await;
    let cookie = server.login().await;
    let (worker, credential) = server.worker().await;
    let ws = server.url.replacen("http:", "ws:", 1) + "/api/worker";
    let mut request = ws.clone().into_client_request().unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    let request = server
        .client
        .post(format!("{}/api/workers/{worker}/rpc", server.url))
        .header("Cookie", &cookie)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .json(&json!({"method":"manager/status","params":{}}));
    let http = tokio::spawn(async move { request.send().await.unwrap() });
    let message = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Wire::Request { id, method, .. } =
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    else {
        panic!("expected worker request")
    };
    assert_eq!(method, "manager/status");
    socket
        .send(Message::Text(
            serde_json::to_string(&Wire::Response {
                id,
                result: Some(json!({"alive":true})),
                error: None,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let response = http.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["alive"], true);
    let revoke = server
        .client
        .delete(format!("{}/api/workers/{worker}", server.url))
        .header("Cookie", &cookie)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::OK);
    let closed = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap();
    assert!(matches!(closed, None | Some(Ok(Message::Close(_)))));
    let mut request = ws.into_client_request().unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    assert!(connect_async(request).await.is_err());
}

#[tokio::test]
async fn enrollment_rate_limit_is_enforced() {
    let server = Server::new().await;
    for index in 0..11 {
        let response = server
            .client
            .post(format!("{}/api/enroll", server.url))
            .json(&json!({"key":"invalid","name":"test"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if index < 10 {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::TOO_MANY_REQUESTS
            }
        );
    }
}

#[tokio::test]
async fn browser_account_management_keeps_current_session_and_revokes_other_signins() {
    let server = Server::new().await;
    let first = server.login().await;
    let second = server.login().await;
    let request = |path: &str, body: Value| {
        server
            .client
            .post(format!("{}{}", server.url, path))
            .header("Cookie", &first)
            .header("Origin", &server.url)
            .header("X-Agentmanager", "1")
            .json(&body)
    };
    let added = request(
        "/api/settings/users",
        json!({"username":"alice","password":"alice initial password"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(added.status(), StatusCode::OK);
    let duplicate = request(
        "/api/settings/users",
        json!({"username":"alice","password":"overwrite should fail"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);
    let alice = server.login_as("alice", "alice initial password").await;
    assert_eq!(server.client.post(format!("{}/api/settings/password",server.url)).header("Cookie",&first).json(&json!({"current_password":"test password long enough","new_password":"updated password long enough"})).send().await.unwrap().status(),StatusCode::FORBIDDEN);
    let wrong=request("/api/settings/password",json!({"current_password":"incorrect password","new_password":"updated password long enough"})).send().await.unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    let changed=request("/api/settings/password",json!({"current_password":"test password long enough","new_password":"updated password long enough"})).send().await.unwrap();
    assert_eq!(changed.status(), StatusCode::OK);
    let current = changed.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    for cookie in [&first, &second] {
        assert_eq!(
            server
                .client
                .get(format!("{}/api/me", server.url))
                .header("Cookie", cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for cookie in [&current, &alice] {
        assert_eq!(
            server
                .client
                .get(format!("{}/api/settings/users", server.url))
                .header("Cookie", cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let removed = server
        .client
        .delete(format!("{}/api/settings/users/alice", server.url))
        .header("Cookie", &current)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        server
            .client
            .get(format!("{}/api/me", server.url))
            .header("Cookie", &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let last = server
        .client
        .delete(format!("{}/api/settings/users/admin", server.url))
        .header("Cookie", &current)
        .header("Origin", &server.url)
        .header("X-Agentmanager", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(last.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn push_and_settings_endpoints_require_human_cookie_and_csrf() {
    let server = Server::new().await;
    let cookie = server.login().await;
    let response = server
        .client
        .get(format!("{}/api/push", server.url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let info = response.json::<Value>().await.unwrap();
    assert!(info["publicKey"].as_str().unwrap().len() > 70);
    assert!(info.get("privateKey").is_none());
    for path in [
        "/api/settings/users",
        "/api/push/status",
        "/api/push/unsubscribe",
    ] {
        assert_eq!(server.client.post(format!("{}{}",server.url,path)).header("Cookie",&cookie).json(&json!({"username":"alice","password":"alice initial password","endpoint":"https://fcm.googleapis.com/wp/test"})).send().await.unwrap().status(),StatusCode::FORBIDDEN);
    }
    for path in ["/api/settings/users", "/api/push"] {
        assert_eq!(
            server
                .client
                .get(format!("{}{}", server.url, path))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let response = server
        .client
        .get(format!("{}/sw.js", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    let source = response.text().await.unwrap();
    assert!(source.contains("notificationclick") && source.contains("showNotification"));
    assert!(!source.contains("caches.open"));
}

#[tokio::test]
async fn reminders_and_search_require_authentication_and_human_csrf() {
    let s = Server::new().await;
    let cookie = s.login().await;
    for op in [
        "create_reminder",
        "list_reminders",
        "cancel_reminder",
        "search",
        "agent_activity",
        "read_notification",
    ] {
        let url = format!("{}/api/board/{op}", s.url);
        let body =
            json!({"message":"Private","dueAt":agentmanager::now()+30,"query":"private","id":1});
        assert_eq!(
            s.client
                .post(&url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            s.client
                .post(&url)
                .header("Cookie", &cookie)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = s
        .client
        .post(format!("{}/api/board/create_reminder", s.url))
        .header("Cookie", &cookie)
        .header("Origin", &s.url)
        .header("X-Agentmanager", "1")
        .json(&json!({"message":"Private","dueAt":agentmanager::now()+30}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn generated_openapi_requires_auth_and_registered_types_validate_real_endpoints() {
    let s = Server::new().await;
    let cookie = s.login().await;
    let url = format!("{}/api/board/openapi.json", s.url);
    assert_eq!(
        s.client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let response = s
        .client
        .get(&url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let doc = response.json::<Value>().await.unwrap();
    assert_eq!(doc["openapi"], "3.1.1");
    assert_eq!(
        doc["components"]["securitySchemes"]["browserSession"]["name"],
        "am"
    );
    let schema = &doc["paths"]["/api/board/create_reminder"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    assert_eq!(schema["properties"]["dueAt"]["type"], "integer");
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "message")
    );
    assert!(
        doc["paths"]["/api/board/create_agent"]["post"]
            .get("x-mcp")
            .is_none()
    );
    assert!(doc["paths"].get("/api/settings/users").is_none());
    assert_eq!(
        s.client
            .get(&url)
            .header("Cookie", &cookie)
            .header("If-None-Match", &etag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );
    // Schema types are executable endpoint validation, not disconnected JSON documentation.
    let response = s
        .client
        .post(format!("{}/api/board/create_reminder", s.url))
        .header("Cookie", &cookie)
        .header("Origin", &s.url)
        .header("X-Agentmanager", "1")
        .json(&json!({"message":"A reminder","dueAt":"not a timestamp"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let mut events = s
        .client
        .get(format!("{}/api/events", s.url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let first = events.chunk().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("heartbeat"));
    for (op, p) in [
        ("agent_activity", json!({})),
        ("list_reminders", json!({})),
        ("search", json!({"query":"not-found"})),
    ] {
        let r = s
            .client
            .post(format!("{}/api/board/{op}", s.url))
            .header("Cookie", &cookie)
            .header("Origin", &s.url)
            .header("X-Agentmanager", "1")
            .json(&p)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{op}");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), events.chunk())
            .await
            .is_err(),
        "Read-only operations must not publish change events"
    );
}

#[tokio::test]
async fn login_backoff_is_per_source_and_enrollment_cannot_exhaust_logins() {
    let server = Server::new().await;
    let attempt = |ip: &str, username: &str, password: &str| {
        server
            .client
            .post(format!("{}/api/login", server.url))
            .header("Origin", &server.url)
            .header("X-Agentmanager", "1")
            .header("X-Forwarded-For", ip)
            .json(&json!({"username":username,"password":password}))
            .send()
    };
    let first = attempt("192.0.2.1", "ADMIN", "wrong").await.unwrap();
    assert_eq!(first.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(first.headers()["retry-after"], "1");
    let early = attempt("198.51.100.1, 192.0.2.1", "another-name", "wrong")
        .await
        .unwrap();
    assert_eq!(early.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(early.headers()["retry-after"], "1");
    assert!(early.headers().get("set-cookie").is_none());
    assert_eq!(
        attempt("192.0.2.2", "admin", "test password long enough")
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let second = attempt("192.0.2.1", "unknown", "wrong").await.unwrap();
    assert_eq!(second.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(second.headers()["retry-after"], "2");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        attempt("192.0.2.1", "admin", "test password long enough")
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let reset = attempt("192.0.2.1", "admin", "wrong").await.unwrap();
    assert_eq!(reset.headers()["retry-after"], "1");
    for _ in 0..11 {
        server
            .client
            .post(format!("{}/api/enroll", server.url))
            .json(&json!({"key":"invalid","name":"test"}))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(
        attempt("192.0.2.3", "admin", "test password long enough")
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}
