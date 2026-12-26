//! Checks the "skill used" log line with `ApimCallerExtractor`. Its own test
//! binary: tracing caches callsite interest globally, so a scoped subscriber
//! misses events when other tests hit the same callsite on other threads.
#![expect(clippy::unwrap_used, reason = "integration test helpers")]

use std::{
    io,
    num::NonZeroU64,
    path::Path,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use skills_server_azure::{ApimCallerExtractor, MAX_BUNDLE_BYTES};
use skills_server_core::{
    AllowedHosts, AppConfig, BundleConfig, SigningKey, build_router, load_catalog,
};
use tracing_subscriber::fmt::MakeWriter;

const PROTOCOL: &str = "2026-07-28";

/// Captures the JSON log lines written while the test runs.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Logs {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

impl Logs {
    /// The `fields` of every "skill used" line.
    fn skill_used(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["fields"].clone())
            .filter(|f| f["message"] == "skill used")
            .collect()
    }
}

async fn spawn_server() -> String {
    let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let config = AppConfig {
        entra: None,
        allowed_hosts: AllowedHosts::Loopback,
        bundle: BundleConfig {
            key: SigningKey::new("k".repeat(32)).unwrap(),
            ttl_secs: NonZeroU64::new(300).unwrap(),
        },
        caller_extractor: Arc::new(ApimCallerExtractor),
    };
    let app = build_router(
        load_catalog(&skills, MAX_BUNDLE_BYTES).unwrap(),
        config,
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn mcp_body(method: &str, params: Value) -> Value {
    let mut body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    body["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
    });
    body
}

async fn call_with_headers(
    base: &str,
    method: &str,
    params: Value,
    extra: &[(&str, &str)],
) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .json(&mcp_body(method, params.clone()));
    if let Some(uri) = params["uri"].as_str() {
        req = req.header("Mcp-Name", uri);
    }
    for &(name, value) in extra {
        req = req.header(name, value);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn skill_fetches_are_logged_with_apim_caller_headers() {
    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(logs.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let base = spawn_server().await;
    let skill = "skill://hello/SKILL.md";

    let resp = call_with_headers(
        &base,
        "skills/get",
        json!({ "uri": skill }),
        &[
            ("x-caller-sub", "sub-1"),
            ("x-caller-oid", "oid-1"),
            ("x-caller-username", "ada@example.test"),
            ("authorization", "Bearer apim-mi-token"),
            ("x-ms-client-principal", "ignored"),
        ],
    )
    .await;
    assert_eq!(resp.status(), 200);

    let resp = call_with_headers(
        &base,
        "resources/read",
        json!({ "uri": skill }),
        &[
            ("authorization", "Bearer apim-mi-token"),
            ("x-ms-client-principal", "ignored"),
        ],
    )
    .await;
    assert_eq!(resp.status(), 200);

    let resp = call_with_headers(
        &base,
        "resources/read",
        json!({ "uri": skill }),
        &[
            ("x-caller-sub", ""),
            ("x-caller-oid", "oid-only"),
            ("x-caller-username", ""),
        ],
    )
    .await;
    assert_eq!(resp.status(), 200);

    // Listing skills or reading a skill's other files is not a use.
    let resp = call_with_headers(
        &base,
        "skills/list",
        json!({}),
        &[("x-caller-sub", "sub-1")],
    )
    .await;
    assert_eq!(resp.status(), 200);
    let resp = call_with_headers(
        &base,
        "resources/read",
        json!({ "uri": "skill://hello/examples.md" }),
        &[("x-caller-sub", "sub-1")],
    )
    .await;
    assert_eq!(resp.status(), 200);

    assert_eq!(
        logs.skill_used(),
        [
            json!({"message": "skill used", "method": "skills/get", "skill": "hello",
                   "uri": skill, "sub": "sub-1", "oid": "oid-1", "user": "ada@example.test"}),
            json!({"message": "skill used", "method": "resources/read", "skill": "hello",
                   "uri": skill}),
            json!({"message": "skill used", "method": "resources/read", "skill": "hello",
                   "uri": skill, "oid": "oid-only"}),
        ]
    );
}
