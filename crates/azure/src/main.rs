//! Azure Functions custom-handler entry point: reads the environment, builds
//! the router, and serves HTTP traffic forwarded by the Functions host.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use skills_server_azure::{
    ApimCallerExtractor, BlobAuth, BlobPrefix, BlobSource, MAX_BUNDLE_BYTES, apply_forwarded_host,
};
use skills_server_core::{
    AllowedHosts, AppConfig, ArchiveConfig, GIT_SHA, RefreshConfig, Refresher, SkillSource,
    build_router,
    env::{bundle_from_env, entra_from_env, env_u64, parse_list, shutdown_signal},
    load_catalog, load_catalogs,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // JSON logs on stdout for Application Insights / Container logs.
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .with_current_span(false)
        .init();

    let entra = entra_from_env(env_nonempty)?;
    let allowed_hosts = AllowedHosts::parse(std::env::var("MCP_ALLOWED_HOSTS").ok().as_deref());
    let listen = Listen::from_env(env_nonempty, &allowed_hosts)?;
    match listen {
        Listen::LoopbackUnauthenticated { .. } => {
            tracing::warn!("MCP_AUTH_DISABLED is on: /mcp has no authentication");
        }
        Listen::AzureFunctions { .. } => {}
    }
    let bundle = bundle_from_env(env_nonempty)?;

    let (skills, refresher) = match archives_from_env(env_nonempty)? {
        archives @ (Archives::Blob { .. } | Archives::BlobPrefix { .. }) => {
            let auth = blob_auth_from_env(env_nonempty, &listen)?;
            let fetch_timeout =
                Duration::from_secs(env_u64(env_nonempty, "SKILLS_FETCH_TIMEOUT_SECS", 5)?);
            let refresh_secs = env_u64(env_nonempty, "SKILLS_REFRESH_SECS", 60)?;
            let refresh_wait =
                Duration::from_millis(env_u64(env_nonempty, "SKILLS_REFRESH_WAIT_MS", 300)?);
            let start_timeout =
                Duration::from_secs(env_u64(env_nonempty, "SKILLS_START_TIMEOUT_SECS", 8)?);
            let archive_config = |multi| -> anyhow::Result<ArchiveConfig> {
                Ok(ArchiveConfig {
                    work_root: PathBuf::from(BLOB_SKILLS_DIR),
                    max_bytes: max_skills_bytes(env_nonempty, &listen)?,
                    max_bundle_bytes: MAX_BUNDLE_BYTES,
                    multi,
                })
            };
            let refresh_config = RefreshConfig {
                interval: Duration::from_secs(refresh_secs),
                wait: refresh_wait,
                task_timeout: fetch_timeout.saturating_mul(2),
                start_timeout,
            };
            let (skills, refresher) = match archives {
                Archives::BlobPrefix { uri } => {
                    let prefix = Arc::new(BlobPrefix::new(&uri, &auth, fetch_timeout)?);
                    Refresher::discover(prefix, archive_config(true)?, refresh_config).await
                }
                Archives::Blob { uris, multi } => {
                    let credential = auth.credential()?;
                    let mut sources: Vec<Arc<dyn SkillSource>> = Vec::with_capacity(uris.len());
                    for uri in &uris {
                        sources.push(Arc::new(BlobSource::with_credential(
                            uri,
                            credential.clone(),
                            fetch_timeout,
                        )?));
                    }
                    Refresher::start(sources, archive_config(multi)?, refresh_config).await
                }
                Archives::Dirs { .. } => unreachable!("matched above"),
            }
            .context("loading skills from Azure Blob Storage")?;
            tracing::info!(
                skills = skills.skill_count(),
                pending = skills.pending_count(),
                "skills catalog loaded"
            );
            // SKILLS_REFRESH_SECS=0 means cold start only: no refresher. An archive
            // that is pending now would stay missing for the life of the worker.
            anyhow::ensure!(
                refresh_secs > 0 || skills.pending_count() == 0,
                "{} skill archive(s) could not be fetched and SKILLS_REFRESH_SECS=0 never retries them",
                skills.pending_count()
            );
            (skills, (refresh_secs > 0).then_some(refresher))
        }
        Archives::Dirs { dirs, multi } => {
            let skills = if multi {
                load_catalogs(&dirs, MAX_BUNDLE_BYTES)
            } else {
                load_catalog(&dirs[0], MAX_BUNDLE_BYTES)
            }
            .context("loading skills from the skills directories")?;
            tracing::info!(
                skills = skills.skill_count(),
                archives = dirs.len(),
                "skills catalog loaded"
            );
            (skills, None)
        }
    };
    tracing::info!(?allowed_hosts, git_sha = GIT_SHA, "starting");

    let app = build_router(
        skills,
        AppConfig {
            entra,
            allowed_hosts,
            bundle,
            caller_extractor: Arc::new(ApimCallerExtractor),
        },
        refresher,
    )?;
    let app = match listen {
        Listen::AzureFunctions { .. } => app.layer(axum::middleware::from_fn(apply_forwarded_host)),
        Listen::LoopbackUnauthenticated { .. } => app,
    };

    let addr = format!("{}:{}", listen.address(), listen.port());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Where Blob Storage sources unpack skills on Linux Flex Consumption.
const BLOB_SKILLS_DIR: &str = "/tmp/skills";

/// 30% of 512 MiB (smallest Flex Consumption instance), matching AWS's 30% memory rule.
const FLEX_MIN_SKILLS_MIB: u64 = 512 * 3 / 10;

/// Most bytes all skill tarballs together may unpack to, from `SKILLS_MAX_MB`.
/// Unset, Azure Functions defaults to 153 MiB (30% of 512 MiB); local mode is unlimited.
fn max_skills_bytes(var: impl Fn(&str) -> Option<String>, listen: &Listen) -> anyhow::Result<u64> {
    let mib = match (var("SKILLS_MAX_MB"), listen) {
        (Some(_), _) => env_u64(&var, "SKILLS_MAX_MB", 0)?,
        (None, Listen::AzureFunctions { .. }) => FLEX_MIN_SKILLS_MIB,
        (None, Listen::LoopbackUnauthenticated { .. }) => return Ok(u64::MAX),
    };
    anyhow::ensure!(mib > 0, "SKILLS_MAX_MB must be above 0");
    Ok(mib.saturating_mul(1024 * 1024))
}

/// Resolve Blob Storage auth. In Azure Functions mode, both `IDENTITY_ENDPOINT`
/// and `IDENTITY_HEADER` must be present — never falling back to anonymous access.
fn blob_auth_from_env(
    var: impl Fn(&str) -> Option<String>,
    listen: &Listen,
) -> anyhow::Result<BlobAuth> {
    let endpoint = var("IDENTITY_ENDPOINT");
    let header = var("IDENTITY_HEADER");
    match (listen, endpoint, header) {
        (Listen::AzureFunctions { .. }, None, _) => {
            anyhow::bail!("IDENTITY_ENDPOINT must be set for Blob Storage on Azure Functions")
        }
        (Listen::AzureFunctions { .. }, _, None) => {
            anyhow::bail!("IDENTITY_HEADER must be set for Blob Storage on Azure Functions")
        }
        (
            Listen::AzureFunctions { .. } | Listen::LoopbackUnauthenticated { .. },
            Some(_),
            Some(_),
        ) => Ok(BlobAuth::ManagedIdentity {
            client_id: var("AZURE_CLIENT_ID"),
        }),
        (Listen::LoopbackUnauthenticated { .. }, None, Some(_)) => {
            anyhow::bail!("IDENTITY_ENDPOINT must be set when IDENTITY_HEADER is set")
        }
        (Listen::LoopbackUnauthenticated { .. }, Some(_), None) => {
            anyhow::bail!("IDENTITY_HEADER must be set when IDENTITY_ENDPOINT is set")
        }
        (Listen::LoopbackUnauthenticated { .. }, None, None) => Ok(BlobAuth::Anonymous),
    }
}

/// Where the skills come from.
#[derive(Debug, PartialEq, Eq)]
enum Archives {
    /// Tarballs in Blob Storage. `multi` when `SKILLS_BLOB_URIS` named them.
    Blob { uris: Vec<String>, multi: bool },
    /// Every tarball under a Blob Storage prefix, listed again on each refresh.
    BlobPrefix { uri: String },
    /// Directories. `multi` when `SKILLS_DIRS` named them.
    Dirs { dirs: Vec<PathBuf>, multi: bool },
}

/// Read one of `SKILLS_BLOB_URI`, `SKILLS_BLOB_URIS` and `SKILLS_BLOB_PREFIX`,
/// else `SKILLS_DIR` / `SKILLS_DIRS`.
fn archives_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Archives> {
    for group in [
        &["SKILLS_BLOB_URI", "SKILLS_BLOB_URIS", "SKILLS_BLOB_PREFIX"][..],
        &["SKILLS_DIR", "SKILLS_DIRS"],
    ] {
        let set: Vec<&str> = group.iter().copied().filter(|v| var(v).is_some()).collect();
        anyhow::ensure!(set.len() <= 1, "set only one of {}", set.join(", "));
    }
    if let Some(uri) = var("SKILLS_BLOB_PREFIX") {
        return Ok(Archives::BlobPrefix { uri });
    }
    if let Some(uri) = var("SKILLS_BLOB_URI") {
        return Ok(Archives::Blob {
            uris: vec![uri],
            multi: false,
        });
    }
    if let Some(list) = var("SKILLS_BLOB_URIS") {
        return Ok(Archives::Blob {
            uris: parse_list("SKILLS_BLOB_URIS", &list)?,
            multi: true,
        });
    }
    match (var("SKILLS_DIR"), var("SKILLS_DIRS")) {
        (_, Some(list)) => Ok(Archives::Dirs {
            dirs: parse_list("SKILLS_DIRS", &list)?
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            multi: true,
        }),
        (dir, None) => Ok(Archives::Dirs {
            dirs: vec![PathBuf::from(dir.unwrap_or_else(|| "./skills".into()))],
            multi: false,
        }),
    }
}

/// Where the server listens, given that it does no authentication itself.
#[derive(Debug, PartialEq, Eq)]
enum Listen {
    /// On Azure Functions custom handler behind APIM + Easy Auth v2.
    AzureFunctions { port: u16 },
    /// `MCP_AUTH_DISABLED` for local use: loopback only, no authentication at all.
    LoopbackUnauthenticated { port: u16 },
}

impl Listen {
    /// `/mcp` has no authentication of its own, so the server starts only where
    /// something else guards it: APIM + Easy Auth v2 on Azure Functions, or
    /// loopback with an explicit opt-in.
    fn from_env(
        var: impl Fn(&str) -> Option<String>,
        allowed_hosts: &AllowedHosts,
    ) -> anyhow::Result<Self> {
        let disabled = var("MCP_AUTH_DISABLED").is_some_and(|v| matches!(v.trim(), "1" | "true"));
        let handler_port = var("FUNCTIONS_CUSTOMHANDLER_PORT");
        if disabled {
            anyhow::ensure!(
                handler_port.is_none(),
                "MCP_AUTH_DISABLED must not be set on Azure Functions"
            );
            anyhow::ensure!(
                matches!(allowed_hosts, AllowedHosts::Loopback),
                "MCP_AUTH_DISABLED requires MCP_ALLOWED_HOSTS to be unset (loopback hosts only)"
            );
            let port = parse_port("PORT", var("PORT").as_deref().unwrap_or("8080"))?;
            return Ok(Self::LoopbackUnauthenticated { port });
        }
        let port = handler_port.with_context(|| {
            "/mcp has no authentication of its own: run as an Azure Functions custom handler \
             (FUNCTIONS_CUSTOMHANDLER_PORT), or set MCP_AUTH_DISABLED=1 to serve on loopback \
             without authentication"
        })?;
        let port = parse_port("FUNCTIONS_CUSTOMHANDLER_PORT", &port)?;
        Ok(Self::AzureFunctions { port })
    }

    fn address(&self) -> &'static str {
        match self {
            Self::AzureFunctions { .. } => "0.0.0.0",
            Self::LoopbackUnauthenticated { .. } => "127.0.0.1",
        }
    }

    fn port(&self) -> u16 {
        match self {
            Self::AzureFunctions { port } | Self::LoopbackUnauthenticated { port } => *port,
        }
    }
}

fn parse_port(name: &str, value: &str) -> anyhow::Result<u16> {
    value
        .trim()
        .parse()
        .with_context(|| format!("{name} must be a valid TCP port (0-65535), got {value:?}"))
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn refuses_to_start_without_a_guard() {
        let err = Listen::from_env(env(&[]), &AllowedHosts::Loopback)
            .unwrap_err()
            .to_string();
        assert!(err.contains("FUNCTIONS_CUSTOMHANDLER_PORT"), "{err}");
        assert!(err.contains("MCP_AUTH_DISABLED"), "{err}");
    }

    #[test]
    fn on_azure_functions_binds_custom_handler_port_on_all_interfaces() {
        let listen = Listen::from_env(
            env(&[("FUNCTIONS_CUSTOMHANDLER_PORT", "12345")]),
            &AllowedHosts::List(vec!["gw.azure-api.net".into()]),
        )
        .unwrap();
        assert_eq!(listen, Listen::AzureFunctions { port: 12345 });
        assert_eq!(listen.address(), "0.0.0.0");
        assert_eq!(listen.port(), 12345);
    }

    #[test]
    fn invalid_custom_handler_port_is_rejected() {
        for bad in ["abc", "70000", "-1"] {
            let err = Listen::from_env(
                env(&[("FUNCTIONS_CUSTOMHANDLER_PORT", bad)]),
                &AllowedHosts::Loopback,
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("FUNCTIONS_CUSTOMHANDLER_PORT"), "{bad}: {err}");
        }
    }

    #[test]
    fn disabled_auth_binds_loopback_only() {
        for value in ["1", "true"] {
            let listen = Listen::from_env(
                env(&[("MCP_AUTH_DISABLED", value)]),
                &AllowedHosts::Loopback,
            )
            .unwrap();
            assert_eq!(listen, Listen::LoopbackUnauthenticated { port: 8080 });
            assert_eq!(listen.address(), "127.0.0.1");
        }
        let custom = Listen::from_env(
            env(&[("MCP_AUTH_DISABLED", "1"), ("PORT", "9091")]),
            &AllowedHosts::Loopback,
        )
        .unwrap();
        assert_eq!(custom, Listen::LoopbackUnauthenticated { port: 9091 });
        let err = Listen::from_env(
            env(&[("MCP_AUTH_DISABLED", "1"), ("PORT", "nope")]),
            &AllowedHosts::Loopback,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("PORT"), "{err}");
    }

    #[test]
    fn disabled_auth_is_refused_off_loopback_and_on_azure_functions() {
        let disabled = ("MCP_AUTH_DISABLED", "1");
        for (vars, hosts) in [
            (vec![disabled], AllowedHosts::Any),
            (vec![disabled], AllowedHosts::List(vec!["a.test".into()])),
            (
                vec![disabled, ("FUNCTIONS_CUSTOMHANDLER_PORT", "8080")],
                AllowedHosts::Loopback,
            ),
        ] {
            assert!(Listen::from_env(env(&vars), &hosts).is_err(), "{vars:?}");
        }
    }

    #[test]
    fn blob_auth_fails_fast_without_managed_identity_env_on_azure() {
        let azure = Listen::AzureFunctions { port: 8080 };
        let err = blob_auth_from_env(env(&[]), &azure)
            .unwrap_err()
            .to_string();
        assert!(err.contains("IDENTITY_ENDPOINT"), "{err}");

        let err = blob_auth_from_env(env(&[("IDENTITY_ENDPOINT", "http://mi")]), &azure)
            .unwrap_err()
            .to_string();
        assert!(err.contains("IDENTITY_HEADER"), "{err}");

        let err = blob_auth_from_env(env(&[("IDENTITY_HEADER", "secret")]), &azure)
            .unwrap_err()
            .to_string();
        assert!(err.contains("IDENTITY_ENDPOINT"), "{err}");

        assert_eq!(
            blob_auth_from_env(
                env(&[
                    ("IDENTITY_ENDPOINT", "http://mi"),
                    ("IDENTITY_HEADER", "secret"),
                ]),
                &azure,
            )
            .unwrap(),
            BlobAuth::ManagedIdentity { client_id: None }
        );

        assert_eq!(
            blob_auth_from_env(
                env(&[
                    ("IDENTITY_ENDPOINT", "http://mi"),
                    ("IDENTITY_HEADER", "secret"),
                    ("AZURE_CLIENT_ID", "cid-1"),
                ]),
                &azure,
            )
            .unwrap(),
            BlobAuth::ManagedIdentity {
                client_id: Some("cid-1".into()),
            }
        );
    }

    #[test]
    fn blob_auth_allows_anonymous_only_on_loopback() {
        let local = Listen::LoopbackUnauthenticated { port: 8080 };
        assert_eq!(
            blob_auth_from_env(env(&[]), &local).unwrap(),
            BlobAuth::Anonymous
        );
        assert!(blob_auth_from_env(env(&[("IDENTITY_ENDPOINT", "http://mi")]), &local).is_err());
        assert!(blob_auth_from_env(env(&[("IDENTITY_HEADER", "secret")]), &local).is_err());
    }

    #[test]
    fn max_skills_bytes_defaults_to_153_mib_on_azure_and_unlimited_locally() {
        let azure = Listen::AzureFunctions { port: 8080 };
        let local = Listen::LoopbackUnauthenticated { port: 8080 };
        assert_eq!(max_skills_bytes(env(&[]), &azure).unwrap(), 153 << 20);
        assert_eq!(max_skills_bytes(env(&[]), &local).unwrap(), u64::MAX);
        assert_eq!(
            max_skills_bytes(env(&[("SKILLS_MAX_MB", "50")]), &azure).unwrap(),
            50 << 20
        );
        for max in ["0", "abc", "-1"] {
            assert!(max_skills_bytes(env(&[("SKILLS_MAX_MB", max)]), &azure).is_err());
        }
    }

    fn archives(vars: &[(&str, &str)]) -> anyhow::Result<Archives> {
        archives_from_env(env(vars))
    }

    #[test]
    fn blob_uri_and_uris_and_prefix_are_parsed() {
        assert_eq!(
            archives(&[(
                "SKILLS_BLOB_URI",
                "https://a.blob.core.windows.net/c/k.tar.gz"
            )])
            .unwrap(),
            Archives::Blob {
                uris: vec!["https://a.blob.core.windows.net/c/k.tar.gz".into()],
                multi: false,
            }
        );
        assert_eq!(
            archives(&[(
                "SKILLS_BLOB_URIS",
                "https://a.blob.core.windows.net/c/a.tar.gz, https://a.blob.core.windows.net/c/b.tar.gz",
            )])
            .unwrap(),
            Archives::Blob {
                uris: vec![
                    "https://a.blob.core.windows.net/c/a.tar.gz".into(),
                    "https://a.blob.core.windows.net/c/b.tar.gz".into(),
                ],
                multi: true,
            }
        );
        assert_eq!(
            archives(&[
                (
                    "SKILLS_BLOB_PREFIX",
                    "https://a.blob.core.windows.net/c/skillsets/"
                ),
                ("SKILLS_DIR", "x"),
            ])
            .unwrap(),
            Archives::BlobPrefix {
                uri: "https://a.blob.core.windows.net/c/skillsets/".into(),
            }
        );
    }

    #[test]
    fn blob_wins_over_dirs_and_mutually_exclusive_vars_fail() {
        let both = [
            (
                "SKILLS_BLOB_URI",
                "https://a.blob.core.windows.net/c/k.tar.gz",
            ),
            ("SKILLS_DIR", "x"),
        ];
        assert!(matches!(archives(&both).unwrap(), Archives::Blob { .. }));
        assert_eq!(
            archives(&[]).unwrap(),
            Archives::Dirs {
                dirs: vec![PathBuf::from("./skills")],
                multi: false,
            }
        );
        for (one, many) in [
            ("SKILLS_BLOB_URI", "SKILLS_BLOB_URIS"),
            ("SKILLS_BLOB_URIS", "SKILLS_BLOB_PREFIX"),
            ("SKILLS_BLOB_URI", "SKILLS_BLOB_PREFIX"),
            ("SKILLS_DIR", "SKILLS_DIRS"),
        ] {
            let err = format!("{:#}", archives(&[(one, "x"), (many, "y")]).unwrap_err());
            assert_eq!(err, format!("set only one of {one}, {many}"));
        }
    }
}
