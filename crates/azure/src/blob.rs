//! Azure Blob Storage skill sources: a `skills.tar.gz` blob streamed and
//! unpacked into a directory the caller chooses, and a container prefix that
//! lists such tarballs.

use std::{
    io::{self, Read},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use azure_core::{
    credentials::TokenCredential,
    http::{ClientOptions, Etag, ExponentialRetryOptions, RetryOptions, StatusCode, Url},
};
use azure_identity::{ManagedIdentityCredential, ManagedIdentityCredentialOptions, UserAssignedId};
use azure_storage_blob::{
    BlobClient, BlobClientOptions, BlobContainerClient, BlobContainerClientOptions,
    models::{BlobClientDownloadOptions, BlobContainerClientListBlobsOptions},
};
use futures::TryStreamExt;
use skills_server_core::{BoxFuture, Discovery, Fetched, SkillSource, is_archive_key, unpack};

/// How Blob Storage requests authenticate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobAuth {
    /// Azure managed identity (system-assigned when `client_id` is `None`,
    /// user-assigned otherwise).
    ManagedIdentity {
        /// Optional client ID of a user-assigned managed identity (`AZURE_CLIENT_ID`).
        client_id: Option<String>,
    },
    /// Anonymous access for local stub HTTP tests. Never used in Azure Functions mode.
    Anonymous,
}

impl BlobAuth {
    /// Build a reusable token credential once so multiple [`BlobSource`]s share
    /// the same managed identity token cache.
    pub fn credential(&self) -> anyhow::Result<Option<Arc<dyn TokenCredential>>> {
        match self {
            Self::ManagedIdentity { client_id } => {
                let options = ManagedIdentityCredentialOptions {
                    user_assigned_id: client_id.clone().map(UserAssignedId::ClientId),
                    ..Default::default()
                };
                let cred = ManagedIdentityCredential::new(Some(options))
                    .context("building ManagedIdentityCredential")?;
                Ok(Some(cred))
            }
            Self::Anonymous => Ok(None),
        }
    }
}

/// `https://<account>.blob.core.windows.net/<container>/<blob>` (or `http://`
/// for anonymous local stub tests) pointing at a gzipped tarball of the skills root.
pub struct BlobSource {
    client: BlobClient,
    uri: String,
    timeout: Duration,
}

impl BlobSource {
    /// Parse `uri` and build a [`BlobSource`] using a pre-built `credential`
    /// (from [`BlobAuth::credential`]) and `timeout`.
    pub fn with_credential(
        uri: &str,
        credential: Option<Arc<dyn TokenCredential>>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        let parsed = parse_blob_uri(uri)?;
        let safe_uri = parsed.full_url();
        let url = Url::parse(&safe_uri)
            .with_context(|| format!("invalid blob URL {:?}", redact_uri(uri)))?;
        let client = BlobClient::new(url, credential, Some(blob_client_options(timeout)))
            .with_context(|| format!("building BlobClient for {safe_uri:?}"))?;
        Ok(Self {
            client,
            uri: safe_uri,
            timeout,
        })
    }

    /// Parse `uri` and build a [`BlobSource`] using `auth` and `timeout`.
    pub fn new(uri: &str, auth: &BlobAuth, timeout: Duration) -> anyhow::Result<Self> {
        Self::with_credential(uri, auth.credential()?, timeout)
    }
}

/// `https://<account>.blob.core.windows.net/<container>/<prefix>/`: every
/// `*.tar.gz` directly under the prefix is one archive.
pub struct BlobPrefix {
    container: BlobContainerClient,
    container_url: String,
    prefix: String,
    credential: Option<Arc<dyn TokenCredential>>,
    timeout: Duration,
}

impl BlobPrefix {
    /// Parse `uri` and build a [`BlobPrefix`] using `auth` and `timeout`.
    /// A prefix without a trailing `/` gets one.
    pub fn new(uri: &str, auth: &BlobAuth, timeout: Duration) -> anyhow::Result<Self> {
        let parsed = parse_prefix_uri(uri)?;
        let credential = auth.credential()?;
        let container_url = parsed.container_url();
        let url = Url::parse(&container_url)
            .with_context(|| format!("invalid container URL {:?}", redact_uri(uri)))?;
        let container = BlobContainerClient::new(
            url,
            credential.clone(),
            Some(container_client_options(timeout)),
        )
        .with_context(|| format!("building BlobContainerClient for {container_url:?}"))?;
        Ok(Self {
            container,
            container_url,
            prefix: parsed.prefix,
            credential,
            timeout,
        })
    }

    fn source_for_key(&self, key: &str) -> anyhow::Result<Arc<dyn SkillSource>> {
        // Append one segment per '/'-separated component: BlobContainerClient::blob_client
        // passes the whole key as a single segment and percent-encodes '/', while
        // Url::parse on a concatenated string would misparse '#', '?', and '%'.
        let mut url = self.container.url().clone();
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("container URL cannot be a base"))?
            .extend(key.split('/'));
        let display_uri = url.to_string();
        let client = BlobClient::new(
            url,
            self.credential.clone(),
            Some(blob_client_options(self.timeout)),
        )
        .with_context(|| format!("building BlobClient for {display_uri:?}"))?;
        Ok(Arc::new(BlobSource {
            client,
            uri: display_uri,
            timeout: self.timeout,
        }))
    }
}

impl Discovery for BlobPrefix {
    fn id(&self) -> String {
        format!("{}/{}", self.container_url, self.prefix)
    }

    /// The archives directly under the prefix, sorted by blob name.
    fn list(&self, limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>> {
        Box::pin(async move {
            let options = BlobContainerClientListBlobsOptions {
                prefix: Some(self.prefix.clone()),
                timeout: timeout_secs(self.timeout),
                ..Default::default()
            };
            let mut pages = self
                .container
                .list_blobs(Some(options))
                .with_context(|| format!("list blobs {}", self.id()))?
                .into_pages();
            let mut keys = Vec::new();
            let deadline = tokio::time::sleep(self.timeout);
            tokio::pin!(deadline);
            loop {
                let next_page = tokio::select! {
                    biased;
                    () = &mut deadline => {
                        anyhow::bail!("list blobs {} timed out after {:?}", self.id(), self.timeout);
                    }
                    res = pages.try_next() => res,
                };
                let page =
                    next_page.map_err(|err| format_blob_error("list blobs", &self.id(), err))?;
                let Some(page) = page else {
                    break;
                };
                let model = page
                    .into_model()
                    .with_context(|| format!("decoding list blobs response for {}", self.id()))?;
                // azure_storage_blob 1.1.0 does not expose `delimiter` on list_blobs;
                // is_archive_key keeps only direct *.tar.gz children under self.prefix.
                keys.extend(
                    model
                        .blob_items
                        .into_iter()
                        .filter_map(|item| item.name)
                        .filter(|name| is_archive_key(name, &self.prefix)),
                );
                if keys.len() > limit {
                    break;
                }
            }
            keys.sort();
            keys.into_iter()
                .map(|key| self.source_for_key(&key))
                .collect()
        })
    }
}

impl SkillSource for BlobSource {
    fn id(&self) -> String {
        self.uri.clone()
    }

    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + self.timeout;
            let options = BlobClientDownloadOptions {
                if_none_match: etag.map(Etag::from),
                timeout: timeout_secs(self.timeout),
                ..Default::default()
            };
            let resp = tokio::time::timeout_at(deadline, self.client.download(Some(options)))
                .await
                .with_context(|| {
                    format!(
                        "download blob {} timed out after {:?}",
                        self.uri, self.timeout
                    )
                })?;
            let resp = match resp {
                Ok(resp) => resp,
                Err(err) if is_not_modified(&err) => return Ok(Fetched::Unchanged),
                Err(err) => return Err(format_blob_error("download blob", &self.uri, err)),
            };
            let etag = resp
                .properties
                .etag
                .map(|tag| tag.as_ref().to_owned())
                .filter(|tag| !tag.is_empty())
                .with_context(|| format!("download blob {} returned no ETag", self.uri))?;
            // Unpack straight from the response stream: no tarball on disk.
            let reader = BodyReader {
                body: resp.body,
                handle: tokio::runtime::Handle::current(),
                deadline,
                timeout: self.timeout,
                uri: self.uri.clone(),
                chunk: Vec::new(),
                pos: 0,
            };
            let bytes =
                tokio::task::spawn_blocking(move || unpack(reader, &dest, max_bytes)).await??;
            Ok(Fetched::Updated { etag, bytes })
        })
    }
}

/// Blocking [`Read`] over an Azure Blob response stream. Only used on a blocking thread.
struct BodyReader {
    body: azure_core::http::response::AsyncResponseBody,
    handle: tokio::runtime::Handle,
    deadline: tokio::time::Instant,
    timeout: Duration,
    uri: String,
    chunk: Vec<u8>,
    pos: usize,
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.chunk.len() {
            match self
                .handle
                .block_on(tokio::time::timeout_at(self.deadline, self.body.try_next()))
            {
                Ok(Ok(Some(next))) => {
                    self.chunk = next.to_vec();
                    self.pos = 0;
                }
                Ok(Ok(None)) => return Ok(0),
                Ok(Err(err)) => return Err(io::Error::other(err)),
                Err(_elapsed) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "download blob {} timed out after {:?}",
                            self.uri, self.timeout
                        ),
                    ));
                }
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct ParsedUri {
    origin: String,
    container: String,
    rest: String,
}

#[derive(Debug)]
struct ParsedBlobUri {
    origin: String,
    container: String,
    blob: String,
}

impl ParsedBlobUri {
    fn full_url(&self) -> String {
        format!("{}/{}/{}", self.origin, self.container, self.blob)
    }
}

#[derive(Debug)]
struct ParsedPrefixUri {
    origin: String,
    container: String,
    prefix: String,
}

impl ParsedPrefixUri {
    fn container_url(&self) -> String {
        format!("{}/{}", self.origin, self.container)
    }
}

/// Remove userinfo, query string, and fragment before logging a URI so
/// accidentally supplied SAS tokens or credentials never leak into logs.
fn redact_uri(uri: &str) -> String {
    let without_suffix = uri.split_once(['?', '#']).map_or(uri, |(before, _)| before);
    if let Some((scheme, after_scheme)) = without_suffix.split_once("://") {
        let authority_end = after_scheme.find('/').unwrap_or(after_scheme.len());
        let (authority, path) = after_scheme.split_at(authority_end);
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        format!("{scheme}://{host}{path}")
    } else {
        without_suffix.to_owned()
    }
}

fn parse_origin_and_path(uri: &str, expected: &str) -> anyhow::Result<ParsedUri> {
    let safe_uri = redact_uri(uri);
    let url = Url::parse(uri).with_context(|| format!("expected {expected}, got {safe_uri:?}"))?;
    anyhow::ensure!(
        matches!(url.scheme(), "https" | "http"),
        "expected {expected} (http or https), got {safe_uri:?}"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "expected {expected} without userinfo, got {safe_uri:?}"
    );
    anyhow::ensure!(
        url.host_str().is_some_and(|h| !h.is_empty()),
        "expected {expected} with a host, got {safe_uri:?}"
    );
    anyhow::ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "expected {expected} without query or fragment, got {safe_uri:?}"
    );
    let path = url.path().strip_prefix('/').unwrap_or(url.path());
    let (container, rest) = path
        .split_once('/')
        .filter(|(c, _)| !c.is_empty())
        .with_context(|| format!("expected {expected}, got {safe_uri:?}"))?;
    let host = url.host_str().unwrap_or_default();
    let origin = match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };
    Ok(ParsedUri {
        origin,
        container: container.to_owned(),
        rest: rest.to_owned(),
    })
}

fn parse_blob_uri(uri: &str) -> anyhow::Result<ParsedBlobUri> {
    let expected = "https://<account>.blob.core.windows.net/<container>/<blob>";
    let parsed = parse_origin_and_path(uri, expected)?;
    anyhow::ensure!(
        !parsed.rest.is_empty() && !parsed.rest.ends_with('/'),
        "expected {expected}, got {:?}",
        redact_uri(uri)
    );
    Ok(ParsedBlobUri {
        origin: parsed.origin,
        container: parsed.container,
        blob: parsed.rest,
    })
}

fn parse_prefix_uri(uri: &str) -> anyhow::Result<ParsedPrefixUri> {
    let expected = "https://<account>.blob.core.windows.net/<container>/<prefix>/";
    let parsed = parse_origin_and_path(uri, expected)?;
    anyhow::ensure!(
        !parsed.rest.is_empty() && parsed.rest != "/" && !parsed.rest.trim_matches('/').is_empty(),
        "expected {expected}, got {:?}",
        redact_uri(uri)
    );
    let prefix = if parsed.rest.ends_with('/') {
        parsed.rest
    } else {
        format!("{}/", parsed.rest)
    };
    Ok(ParsedPrefixUri {
        origin: parsed.origin,
        container: parsed.container,
        prefix,
    })
}

fn timeout_secs(timeout: Duration) -> Option<i32> {
    i32::try_from(timeout.as_secs()).ok().filter(|&s| s > 0)
}

fn is_not_modified(err: &azure_core::Error) -> bool {
    err.http_status() == Some(StatusCode::NotModified)
}

fn format_blob_error(op: &str, uri: &str, err: azure_core::Error) -> anyhow::Error {
    match err.http_status() {
        Some(status) => {
            anyhow::Error::new(err).context(format!("{op} {uri} failed with HTTP {status}"))
        }
        None => anyhow::Error::new(err).context(format!("{op} {uri} failed")),
    }
}

fn client_options(timeout: Duration) -> ClientOptions {
    let max_total_elapsed =
        azure_core::time::Duration::try_from(timeout).unwrap_or(azure_core::time::Duration::MAX);
    ClientOptions {
        retry: RetryOptions::exponential(ExponentialRetryOptions {
            max_total_elapsed,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn blob_client_options(timeout: Duration) -> BlobClientOptions {
    BlobClientOptions {
        client_options: client_options(timeout),
        ..Default::default()
    }
}

fn container_client_options(timeout: Duration) -> BlobContainerClientOptions {
    BlobContainerClientOptions {
        client_options: client_options(timeout),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_uris_are_validated_and_secrets_are_redacted() {
        let parsed =
            parse_blob_uri("https://acct.blob.core.windows.net/skills/set/a.tar.gz").unwrap();
        assert_eq!(
            parsed.full_url(),
            "https://acct.blob.core.windows.net/skills/set/a.tar.gz"
        );
        let stub = parse_blob_uri("http://127.0.0.1:8080/c/skills.tar.gz").unwrap();
        assert_eq!(stub.full_url(), "http://127.0.0.1:8080/c/skills.tar.gz");
        for bad in [
            "ftp://acct.blob.core.windows.net/c/a.tar.gz",
            "https://acct.blob.core.windows.net/c/",
            "https://acct.blob.core.windows.net/c",
            "https://acct.blob.core.windows.net//a.tar.gz",
            "https://acct.blob.core.windows.net/c/dir/",
            "https://acct.blob.core.windows.net/c/a.tar.gz?sv=1&sig=TOPSECRET",
            "https://user:TOPSECRET@acct.blob.core.windows.net/c/a.tar.gz",
            "https://acct.blob.core.windows.net/c/a.tar.gz#TOPSECRET",
            "not-a-url",
        ] {
            let err = format!("{:#}", parse_blob_uri(bad).unwrap_err());
            assert!(!err.contains("TOPSECRET"), "{bad}: leaked secret in {err}");
        }
    }

    #[test]
    fn prefix_uris_are_checked_and_get_a_trailing_slash() {
        let parsed =
            parse_prefix_uri("https://acct.blob.core.windows.net/skills/skillsets").unwrap();
        assert_eq!(
            parsed.container_url(),
            "https://acct.blob.core.windows.net/skills"
        );
        assert_eq!(parsed.prefix, "skillsets/");

        let already = parse_prefix_uri("http://127.0.0.1:9000/skills/a/b/").unwrap();
        assert_eq!(already.container_url(), "http://127.0.0.1:9000/skills");
        assert_eq!(already.prefix, "a/b/");

        for bad in [
            "https://acct.blob.core.windows.net/skills/",
            "https://acct.blob.core.windows.net/skills//",
            "https://acct.blob.core.windows.net/skills",
            "https://acct.blob.core.windows.net//p/",
            "ftp://acct.blob.core.windows.net/skills/p/",
            "https://acct.blob.core.windows.net/skills/p/?comp=list&sig=TOPSECRET",
            "skills/p/",
        ] {
            let err = format!("{:#}", parse_prefix_uri(bad).unwrap_err());
            assert!(!err.contains("TOPSECRET"), "{bad}: leaked secret in {err}");
        }
    }

    #[test]
    fn source_for_key_preserves_slashes_and_encodes_special_characters() {
        let prefix = BlobPrefix::new(
            "http://127.0.0.1:9000/skills/skillsets/",
            &BlobAuth::Anonymous,
            Duration::from_secs(1),
        )
        .unwrap();
        let source = prefix.source_for_key("skillsets/a#b?c%20.tar.gz").unwrap();
        assert_eq!(
            source.id(),
            "http://127.0.0.1:9000/skills/skillsets/a%23b%3Fc%2520.tar.gz"
        );
    }

    #[test]
    fn not_modified_status_maps_to_unchanged() {
        let err_304 = azure_core::Error::with_error_fn(
            azure_core::error::ErrorKind::HttpResponse {
                status: StatusCode::NotModified,
                error_code: None,
                raw_response: None,
            },
            std::io::Error::other("not modified"),
            || "304".to_owned(),
        );
        assert!(is_not_modified(&err_304));

        let err_404 = azure_core::Error::with_error_fn(
            azure_core::error::ErrorKind::HttpResponse {
                status: StatusCode::NotFound,
                error_code: None,
                raw_response: None,
            },
            std::io::Error::other("not found"),
            || "404".to_owned(),
        );
        assert!(!is_not_modified(&err_404));
        let formatted = format_blob_error("download blob", "https://x/c/b", err_404).to_string();
        assert!(formatted.contains("https://x/c/b"), "{formatted}");
        assert!(formatted.contains("404"), "{formatted}");
    }

    #[test]
    fn managed_identity_rejects_plain_http_blob_uri() {
        let auth = BlobAuth::ManagedIdentity { client_id: None };
        assert!(
            BlobSource::new(
                "http://127.0.0.1:8080/c/a.tar.gz",
                &auth,
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
}
