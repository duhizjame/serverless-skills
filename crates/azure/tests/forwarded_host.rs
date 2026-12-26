//! Verifies `apply_forwarded_host` preserves the public APIM hostname across
//! OAuth metadata, `bundle://<name>`, and `/mcp`, while failing closed when
//! missing, disallowed, duplicated, or malformed.
#![expect(clippy::unwrap_used, reason = "integration test helpers")]

use std::{num::NonZeroU64, path::Path, sync::Arc};

use axum::{http::HeaderValue, middleware};
use serde_json::{Value, json};
use skills_server_azure::{ApimCallerExtractor, MAX_BUNDLE_BYTES, apply_forwarded_host};
use skills_server_core::{
    AllowedHosts, AppConfig, BundleConfig, EntraConfig, SigningKey, build_router, load_catalog,
};

const PROTOCOL: &str = "2026-07-28";

async fn spawn_server() -> String {
    let skills = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let config = AppConfig {
        entra: Some(EntraConfig {
            authorize_url: "https://login.microsoftonline.com/tid/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/tid/oauth2/v2.0/token".into(),
            scope: "api://cid/skills.read".into(),
        }),
        allowed_hosts: AllowedHosts::List(vec!["gw.azure-api.net".into()]),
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
    .unwrap()
    .layer(middleware::from_fn(apply_forwarded_host));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn call_mcp(
    base: &str,
    method: &str,
    params: Value,
    extra: &[(&str, &str)],
) -> reqwest::Response {
    let mut body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params.clone()});
    body["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
    });
    let mut req = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .json(&body);
    if let Some(uri) = params["uri"].as_str() {
        req = req.header("Mcp-Name", uri);
    }
    for &(name, value) in extra {
        req = req.header(name, value);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn forwarded_host_preserves_public_apim_host_and_fails_closed() {
    let base = spawn_server().await;
    let client = reqwest::Client::new();

    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
    ] {
        let resp = client
            .get(format!("{base}{path}"))
            .header("host", "fn.azurewebsites.net")
            .header("x-forwarded-host", "gw.azure-api.net")
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        let body = resp.text().await.unwrap();
        assert!(body.contains("https://gw.azure-api.net"), "{path}: {body}");
        assert!(!body.contains("fn.azurewebsites.net"), "{path}: {body}");
    }

    let resp = call_mcp(
        &base,
        "resources/read",
        json!({ "uri": "bundle://hello" }),
        &[
            ("host", "fn.azurewebsites.net"),
            ("x-forwarded-host", "gw.azure-api.net"),
            ("x-forwarded-proto", "https"),
        ],
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let text = body["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("https://gw.azure-api.net/bundle/hello?"),
        "{text}"
    );

    // Health probe without X-Forwarded-Host still succeeds.
    let resp = client
        .get(format!("{base}/healthz"))
        .header("host", "fn.azurewebsites.net")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Duplicate X-Forwarded-Host -> 400.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("fn.azurewebsites.net"));
    headers.append(
        "x-forwarded-host",
        HeaderValue::from_static("gw.azure-api.net"),
    );
    headers.append(
        "x-forwarded-host",
        HeaderValue::from_static("other.azure-api.net"),
    );
    let resp = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .headers(headers)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // Malformed X-Forwarded-Host -> 400.
    for bad in ["", "gw.azure-api.net, other.test"] {
        let resp = client
            .get(format!("{base}/.well-known/oauth-protected-resource"))
            .header("host", "fn.azurewebsites.net")
            .header("x-forwarded-host", bad)
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "{bad:?}");
    }

    // Disallowed X-Forwarded-Host -> 403.
    let resp = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .header("host", "fn.azurewebsites.net")
        .header("x-forwarded-host", "evil.example")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // Absent X-Forwarded-Host with internal Function hostname -> 403 (fail closed).
    let resp = call_mcp(
        &base,
        "skills/list",
        json!({}),
        &[
            ("host", "fn.azurewebsites.net"),
            ("x-forwarded-proto", "https"),
        ],
    )
    .await;
    assert_eq!(resp.status(), 403);
}
