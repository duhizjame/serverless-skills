//! S3 skill sources: a `skills.tar.gz` in S3, streamed and unpacked into a
//! directory the caller chooses, and an S3 prefix that lists such tarballs.

use std::{
    io::{self, Read},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use aws_sdk_s3::{Client, primitives::ByteStream};
use skills_server_core::{BoxFuture, Discovery, Fetched, SkillSource, is_archive_key, unpack};

/// `s3://bucket/key` pointing at a gzipped tarball of the skills root.
pub struct S3Source {
    client: Client,
    bucket: String,
    key: String,
}

impl S3Source {
    /// The AWS config every S3 call uses: region and credentials from the
    /// standard AWS environment, calls timing out after `timeout`. Load it
    /// once and share it between archives.
    pub async fn sdk_config(timeout: Duration) -> aws_config::SdkConfig {
        let timeouts = aws_config::timeout::TimeoutConfig::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .operation_timeout(timeout)
            .build();
        aws_config::from_env().timeout_config(timeouts).load().await
    }

    /// Parse `uri` and build an S3 client from `config`.
    pub fn with_config(config: &aws_config::SdkConfig, uri: &str) -> anyhow::Result<Self> {
        let (bucket, key) = split_uri(uri)
            .filter(|(_, k)| !k.is_empty())
            .with_context(|| format!("expected s3://bucket/key, got {uri:?}"))?;
        Ok(Self {
            client: Client::new(config),
            bucket: bucket.into(),
            key: key.into(),
        })
    }

    /// [`sdk_config`](Self::sdk_config) and [`with_config`](Self::with_config) in one.
    pub async fn new(uri: &str, timeout: Duration) -> anyhow::Result<Self> {
        Self::with_config(&Self::sdk_config(timeout).await, uri)
    }
}

/// `s3://bucket/prefix/`: every `*.tar.gz` directly under the prefix is one
/// archive.
pub struct S3Prefix {
    client: Client,
    bucket: String,
    prefix: String,
}

impl S3Prefix {
    /// Parse `uri` and build an S3 client whose calls time out after `timeout`.
    /// A prefix without a trailing `/` gets one.
    pub async fn new(uri: &str, timeout: Duration) -> anyhow::Result<Self> {
        let (bucket, prefix) = split_uri(uri)
            .filter(|(_, p)| !p.is_empty() && *p != "/")
            .with_context(|| format!("expected s3://bucket/prefix/, got {uri:?}"))?;
        let prefix = if prefix.ends_with('/') {
            prefix.to_owned()
        } else {
            format!("{prefix}/")
        };
        Ok(Self {
            client: Client::new(&S3Source::sdk_config(timeout).await),
            bucket: bucket.into(),
            prefix,
        })
    }
}

impl Discovery for S3Prefix {
    fn id(&self) -> String {
        format!("s3://{}/{}", self.bucket, self.prefix)
    }

    /// The archives directly under the prefix, sorted by key.
    fn list(&self, limit: usize) -> BoxFuture<'_, anyhow::Result<Vec<Arc<dyn SkillSource>>>> {
        Box::pin(async move {
            let mut keys = Vec::new();
            let mut token = None;
            loop {
                let page = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(&self.prefix)
                    .delimiter("/")
                    .set_continuation_token(token)
                    .send()
                    .await
                    .with_context(|| format!("ListObjectsV2 {}", self.id()))?;
                keys.extend(
                    page.contents()
                        .iter()
                        .filter_map(|object| object.key())
                        .filter(|key| is_archive_key(key, &self.prefix))
                        .map(str::to_owned),
                );
                token = page.next_continuation_token().map(str::to_owned);
                if token.is_none() || keys.len() > limit {
                    break;
                }
            }
            keys.sort();
            Ok(keys
                .into_iter()
                .map(|key| -> Arc<dyn SkillSource> {
                    Arc::new(S3Source {
                        client: self.client.clone(),
                        bucket: self.bucket.clone(),
                        key,
                    })
                })
                .collect())
        })
    }
}

/// `s3://bucket/rest` → `(bucket, rest)`, with a non-empty bucket.
fn split_uri(uri: &str) -> Option<(&str, &str)> {
    uri.strip_prefix("s3://")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(b, _)| !b.is_empty())
}

impl SkillSource for S3Source {
    fn id(&self) -> String {
        format!("s3://{}/{}", self.bucket, self.key)
    }

    fn fetch(
        &self,
        etag: Option<String>,
        dest: PathBuf,
        max_bytes: u64,
    ) -> BoxFuture<'_, anyhow::Result<Fetched>> {
        Box::pin(async move {
            let resp = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(&self.key)
                .set_if_none_match(etag)
                .send()
                .await;
            let resp = match resp {
                Ok(resp) => resp,
                Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 304) => {
                    return Ok(Fetched::Unchanged);
                }
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("GetObject s3://{}/{}", self.bucket, self.key)));
                }
            };
            let etag = resp
                .e_tag()
                .context("GetObject returned no ETag")?
                .to_owned();
            // Unpack straight from the response stream: no tarball on disk.
            let reader = BodyReader {
                body: resp.body,
                handle: tokio::runtime::Handle::current(),
                chunk: Vec::new(),
                pos: 0,
            };
            let bytes =
                tokio::task::spawn_blocking(move || unpack(reader, &dest, max_bytes)).await??;
            Ok(Fetched::Updated { etag, bytes })
        })
    }
}

/// Blocking [`Read`] over an S3 response body. Only used on a blocking thread.
struct BodyReader {
    body: ByteStream,
    handle: tokio::runtime::Handle,
    chunk: Vec<u8>,
    pos: usize,
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.chunk.len() {
            match self.handle.block_on(self.body.try_next()) {
                Ok(Some(next)) => {
                    self.chunk = next.to_vec();
                    self.pos = 0;
                }
                Ok(None) => return Ok(0),
                Err(e) => return Err(io::Error::other(e)),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prefix_uris_are_checked_and_get_a_trailing_slash() {
        let timeout = Duration::from_secs(1);
        let prefix = S3Prefix::new("s3://b/skillsets", timeout).await.unwrap();
        assert_eq!(prefix.id(), "s3://b/skillsets/");
        for bad in ["s3://b/", "s3://b//", "s3:///p/", "b/p/", "s3://b"] {
            assert!(S3Prefix::new(bad, timeout).await.is_err(), "{bad}");
        }
    }
}
