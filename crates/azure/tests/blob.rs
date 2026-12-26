//! Integration tests for `BlobSource` and `BlobPrefix` against a local `axum`
//! stub mimicking the Azure Blob Storage REST endpoints.
#![expect(clippy::unwrap_used, reason = "integration test helpers")]

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use skills_server_azure::{BlobAuth, BlobPrefix, BlobSource};
use skills_server_core::{Discovery, Fetched, SkillSource};
use tar::EntryType;

fn make_tarball(skill_name: &str, body: &[u8]) -> Vec<u8> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let mut hdr = tar::Header::new_gnu();
    hdr.set_entry_type(EntryType::Regular);
    hdr.set_size(u64::try_from(body.len()).unwrap());
    hdr.set_mode(0o644);
    builder
        .append_data(&mut hdr, format!("{skill_name}/SKILL.md"), body)
        .unwrap();
    builder.into_inner().unwrap().finish().unwrap()
}

struct StubBlob {
    etag: Option<String>,
    body: Vec<u8>,
}

struct StubPage {
    names: Vec<String>,
    next_marker: Option<String>,
}

#[derive(Default)]
struct StubState {
    blobs: HashMap<String, StubBlob>,
    pages: Vec<StubPage>,
    list_calls: AtomicUsize,
    download_paths: tokio::sync::Mutex<Vec<String>>,
    status_override: Option<StatusCode>,
}

async fn handle_container(
    State(state): State<Arc<StubState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if query.get("comp").map(String::as_str) != Some("list")
        || query.get("restype").map(String::as_str) != Some("container")
        || query.get("prefix").map(String::as_str) != Some("skillsets/")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    state.list_calls.fetch_add(1, Ordering::SeqCst);
    if let Some(status) = state.status_override {
        return (status, "stub list error").into_response();
    }
    let page_idx = match query.get("marker").map(String::as_str) {
        None => 0,
        Some("p2") => 1,
        Some("p3") => 2,
        Some(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(page) = state.pages.get(page_idx) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut items = String::new();
    for name in &page.names {
        items.push_str("<Blob><Name>");
        items.push_str(name);
        items.push_str("</Name></Blob>");
    }
    let marker_xml = page
        .next_marker
        .as_deref()
        .map_or_else(String::new, |m| format!("<NextMarker>{m}</NextMarker>"));
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><EnumerationResults><Blobs>{items}</Blobs>{marker_xml}</EnumerationResults>"#
    );
    ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
}

async fn handle_blob(
    State(state): State<Arc<StubState>>,
    Path((_container, blob)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    state.download_paths.lock().await.push(blob.clone());
    if let Some(status) = state.status_override {
        return (status, "stub error").into_response();
    }
    let Some(entry) = state.blobs.get(&blob) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let (Some(expected), Some(inm)) = (
        entry.etag.as_deref(),
        headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok()),
    ) && inm == expected
    {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let mut resp = entry.body.clone().into_response();
    if let Some(etag) = entry.etag.as_deref() {
        resp.headers_mut()
            .insert(header::ETAG, HeaderValue::from_str(etag).unwrap());
    }
    resp
}

async fn spawn_stub(state: Arc<StubState>) -> String {
    let app = Router::new()
        .route("/{container}", get(handle_container))
        .route("/{container}/{*blob}", get(handle_blob))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn fetch_unpacks_streams_handles_304_and_enforces_etag_and_limits() {
    let payload = make_tarball("hello", b"---\nname: hello\ndescription: hi\n---\n");
    let mut state = StubState::default();
    state.blobs.insert(
        "skillsets/hello.tar.gz".into(),
        StubBlob {
            etag: Some("\"v1\"".into()),
            body: payload,
        },
    );
    state.blobs.insert(
        "skillsets/no-etag.tar.gz".into(),
        StubBlob {
            etag: None,
            body: make_tarball("noetag", b"x"),
        },
    );
    let base = spawn_stub(Arc::new(state)).await;
    let source = BlobSource::new(
        &format!("{base}/skills/skillsets/hello.tar.gz"),
        &BlobAuth::Anonymous,
        Duration::from_secs(5),
    )
    .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let fetched = source
        .fetch(None, tmp.path().join("v1"), 1024 * 1024)
        .await
        .unwrap();
    let Fetched::Updated { etag, bytes } = fetched else {
        panic!("expected Fetched::Updated");
    };
    assert_eq!(etag, "\"v1\"");
    assert!(bytes > 0);
    assert!(tmp.path().join("v1/hello/SKILL.md").is_file());

    let unchanged = source
        .fetch(Some(etag), tmp.path().join("v2"), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(unchanged, Fetched::Unchanged);
    assert!(!tmp.path().join("v2").exists());

    let too_small = source
        .fetch(None, tmp.path().join("small"), 4)
        .await
        .unwrap_err();
    assert!(format!("{too_small:#}").contains("limit"), "{too_small:#}");

    let no_etag = BlobSource::new(
        &format!("{base}/skills/skillsets/no-etag.tar.gz"),
        &BlobAuth::Anonymous,
        Duration::from_secs(5),
    )
    .unwrap();
    let err = no_etag
        .fetch(None, tmp.path().join("noetag"), 1024 * 1024)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("no ETag"), "{err:#}");

    let missing = BlobSource::new(
        &format!("{base}/skills/skillsets/missing.tar.gz"),
        &BlobAuth::Anonymous,
        Duration::from_secs(5),
    )
    .unwrap();
    let err = missing
        .fetch(None, tmp.path().join("missing"), 1024 * 1024)
        .await
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("missing.tar.gz"), "{msg}");
    assert!(msg.contains("404"), "{msg}");
}

#[tokio::test]
async fn list_paginates_filters_sorts_and_stops_after_limit() {
    let state = Arc::new(StubState {
        blobs: HashMap::from([(
            "skillsets/alpha.tar.gz".into(),
            StubBlob {
                etag: Some("\"a\"".into()),
                body: make_tarball("alpha", b"a"),
            },
        )]),
        pages: vec![
            StubPage {
                names: vec![
                    "skillsets/zeta.tar.gz".into(),
                    "skillsets/README.md".into(),
                    "skillsets/nested/inner.tar.gz".into(),
                ],
                next_marker: Some("p2".into()),
            },
            StubPage {
                names: vec![
                    "skillsets/alpha.tar.gz".into(),
                    "skillsets/.tar.gz".into(),
                    "skillsets/beta.tar.gz".into(),
                ],
                next_marker: Some("p3".into()),
            },
            StubPage {
                names: vec!["skillsets/gamma.tar.gz".into()],
                next_marker: None,
            },
        ],
        ..Default::default()
    });
    let base = spawn_stub(state.clone()).await;
    let prefix = BlobPrefix::new(
        &format!("{base}/skills/skillsets"),
        &BlobAuth::Anonymous,
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(prefix.id(), format!("{base}/skills/skillsets/"));

    // Limit 2 stops after page 2 (3 valid keys found > limit 2) without hitting page 3.
    let limited = prefix.list(2).await.unwrap();
    let ids: Vec<String> = limited.iter().map(|s| s.id()).collect();
    assert_eq!(
        ids,
        [
            format!("{base}/skills/skillsets/alpha.tar.gz"),
            format!("{base}/skills/skillsets/beta.tar.gz"),
            format!("{base}/skills/skillsets/zeta.tar.gz"),
        ]
    );
    assert_eq!(state.list_calls.load(Ordering::SeqCst), 2);

    // Fetching a discovered source must preserve `/` rather than percent-encoding it.
    let tmp = tempfile::tempdir().unwrap();
    let fetched = limited[0]
        .fetch(None, tmp.path().join("alpha"), 1024 * 1024)
        .await
        .unwrap();
    assert!(matches!(fetched, Fetched::Updated { .. }));
    assert!(tmp.path().join("alpha/alpha/SKILL.md").is_file());
    assert_eq!(
        *state.download_paths.lock().await,
        ["skillsets/alpha.tar.gz"]
    );
}

#[tokio::test]
async fn list_surfaces_non_2xx_status_and_prefix_uri() {
    let state = Arc::new(StubState {
        status_override: Some(StatusCode::FORBIDDEN),
        ..Default::default()
    });
    let base = spawn_stub(state).await;
    let prefix = BlobPrefix::new(
        &format!("{base}/skills/skillsets/"),
        &BlobAuth::Anonymous,
        Duration::from_secs(5),
    )
    .unwrap();
    let err = format!("{:#}", prefix.list(16).await.err().unwrap());
    assert!(err.contains("skillsets/"), "{err}");
    assert!(err.contains("403"), "{err}");
}
