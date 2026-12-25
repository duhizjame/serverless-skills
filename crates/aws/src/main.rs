//! Lambda entry point: reads the environment, builds the router and serves it.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use skills_server::{LambdaCallerExtractor, MAX_BUNDLE_BYTES, S3Prefix, S3Source};
use skills_server_core::{
    AllowedHosts, AppConfig, ArchiveConfig, GIT_SHA, RefreshConfig, Refresher, SkillSource,
    build_router,
    env::{bundle_from_env, entra_from_env, env_u64, parse_list, shutdown_signal},
    load_catalog, load_catalogs,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // JSON logs on stdout → CloudWatch.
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
    if listen == Listen::LoopbackUnauthenticated {
        tracing::warn!("MCP_AUTH_DISABLED is on: /mcp has no authentication");
    }
    let bundle = bundle_from_env(env_nonempty)?;

    // Loaded once, outside the per-request factory: warm invocations reuse it.
    let (skills, refresher) = match archives_from_env(env_nonempty)? {
        archives @ (Archives::S3 { .. } | Archives::S3Prefix { .. }) => {
            let fetch_timeout =
                Duration::from_secs(env_u64(env_nonempty, "SKILLS_FETCH_TIMEOUT_SECS", 5)?);
            let refresh_secs = env_u64(env_nonempty, "SKILLS_REFRESH_SECS", 60)?;
            let refresh_wait =
                Duration::from_millis(env_u64(env_nonempty, "SKILLS_REFRESH_WAIT_MS", 300)?);
            let start_timeout =
                Duration::from_secs(env_u64(env_nonempty, "SKILLS_START_TIMEOUT_SECS", 8)?);
            let archive_config = |multi| -> anyhow::Result<ArchiveConfig> {
                Ok(ArchiveConfig {
                    work_root: PathBuf::from(S3_SKILLS_DIR),
                    max_bytes: max_skills_bytes(env_nonempty)?,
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
                Archives::S3Prefix { uri } => {
                    let prefix = Arc::new(S3Prefix::new(&uri, fetch_timeout).await?);
                    Refresher::discover(prefix, archive_config(true)?, refresh_config).await
                }
                Archives::S3 { uris, multi } => {
                    let aws = S3Source::sdk_config(fetch_timeout).await;
                    let mut sources: Vec<Arc<dyn SkillSource>> = Vec::with_capacity(uris.len());
                    for uri in &uris {
                        sources.push(Arc::new(S3Source::with_config(&aws, uri)?));
                    }
                    Refresher::start(sources, archive_config(multi)?, refresh_config).await
                }
                Archives::Dirs { .. } => unreachable!("matched above"),
            }
            .context("loading skills from S3")?;
            tracing::info!(
                skills = skills.skill_count(),
                pending = skills.pending_count(),
                "skills catalog loaded"
            );
            // SKILLS_REFRESH_SECS=0 means cold start only: no refresher. An archive
            // that is pending now would stay missing for the life of the container.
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
            caller_extractor: Arc::new(LambdaCallerExtractor),
        },
        refresher,
    )?;

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("{}:{port}", listen.address())).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Where the S3 source unpacks the skills on Lambda.
const S3_SKILLS_DIR: &str = "/tmp/skills";

/// Most bytes all the skills tarballs together may unpack to, from `SKILLS_MAX_MB`. Unset, it
/// is 30% of `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`: a reload holds two catalogs of
/// about 1.0 to 1.3 times the file bytes each, plus about 40 MB for the
/// server and the Lambda Web Adapter. Outside Lambda, with neither variable
/// set, there is no limit.
fn max_skills_bytes(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<u64> {
    let mib = match (var("SKILLS_MAX_MB"), var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE")) {
        (Some(_), _) => env_u64(&var, "SKILLS_MAX_MB", 0)?,
        (None, Some(_)) => env_u64(&var, "AWS_LAMBDA_FUNCTION_MEMORY_SIZE", 0)? * 3 / 10,
        (None, None) => return Ok(u64::MAX),
    };
    anyhow::ensure!(mib > 0, "SKILLS_MAX_MB must be above 0");
    Ok(mib.saturating_mul(1024 * 1024))
}

/// Where the skills come from.
#[derive(Debug, PartialEq, Eq)]
enum Archives {
    /// Tarballs in S3. `multi` when `SKILLS_S3_URIS` named them.
    S3 { uris: Vec<String>, multi: bool },
    /// Every tarball under an S3 prefix, listed again on each refresh.
    S3Prefix { uri: String },
    /// Directories. `multi` when `SKILLS_DIRS` named them.
    Dirs { dirs: Vec<PathBuf>, multi: bool },
}

/// Read one of `SKILLS_S3_URI`, `SKILLS_S3_URIS` and `SKILLS_S3_PREFIX`, else
/// `SKILLS_DIR` / `SKILLS_DIRS`. A singular variable is one archive that needs
/// no manifest; the others name archives that each need a manifest that names
/// them.
fn archives_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Archives> {
    for group in [
        &["SKILLS_S3_URI", "SKILLS_S3_URIS", "SKILLS_S3_PREFIX"][..],
        &["SKILLS_DIR", "SKILLS_DIRS"],
    ] {
        let set: Vec<&str> = group.iter().copied().filter(|v| var(v).is_some()).collect();
        anyhow::ensure!(set.len() <= 1, "set only one of {}", set.join(", "));
    }
    if let Some(uri) = var("SKILLS_S3_PREFIX") {
        return Ok(Archives::S3Prefix { uri });
    }
    if let Some(uri) = var("SKILLS_S3_URI") {
        return Ok(Archives::S3 {
            uris: vec![uri],
            multi: false,
        });
    }
    if let Some(list) = var("SKILLS_S3_URIS") {
        return Ok(Archives::S3 {
            uris: parse_list("SKILLS_S3_URIS", &list)?,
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
    /// On Lambda, behind the API Gateway JWT authorizer, through the Web Adapter.
    Lambda,
    /// `MCP_AUTH_DISABLED` for local use: loopback only, no authentication at all.
    LoopbackUnauthenticated,
}

impl Listen {
    /// `/mcp` has no authentication of its own, so the server starts only where
    /// something else guards it: the gateway on Lambda, or loopback with an
    /// explicit opt-in.
    fn from_env(
        var: impl Fn(&str) -> Option<String>,
        allowed_hosts: &AllowedHosts,
    ) -> anyhow::Result<Self> {
        let disabled = var("MCP_AUTH_DISABLED").is_some_and(|v| matches!(v.trim(), "1" | "true"));
        if disabled {
            anyhow::ensure!(
                var("AWS_LAMBDA_FUNCTION_NAME").is_none(),
                "MCP_AUTH_DISABLED must not be set on Lambda"
            );
            anyhow::ensure!(
                matches!(allowed_hosts, AllowedHosts::Loopback),
                "MCP_AUTH_DISABLED requires MCP_ALLOWED_HOSTS to be unset (loopback hosts only)"
            );
            return Ok(Self::LoopbackUnauthenticated);
        }
        anyhow::ensure!(
            var("AWS_LAMBDA_FUNCTION_NAME").is_some(),
            "/mcp has no authentication of its own: run behind the API Gateway JWT authorizer, \
             or set MCP_AUTH_DISABLED=1 to serve on loopback without authentication"
        );
        Ok(Self::Lambda)
    }

    fn address(&self) -> &'static str {
        match self {
            Self::Lambda => "0.0.0.0",
            Self::LoopbackUnauthenticated => "127.0.0.1",
        }
    }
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
    fn the_app_refuses_to_start_without_a_guard() {
        let err = Listen::from_env(env(&[]), &AllowedHosts::Loopback)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MCP_AUTH_DISABLED"), "{err}");
    }

    #[test]
    fn on_lambda_the_app_listens_on_all_interfaces() {
        let listen = Listen::from_env(
            env(&[("AWS_LAMBDA_FUNCTION_NAME", "f")]),
            &AllowedHosts::Any,
        )
        .unwrap();
        assert_eq!(listen, Listen::Lambda);
        assert_eq!(listen.address(), "0.0.0.0");
    }

    #[test]
    fn disabled_auth_binds_loopback_only() {
        for value in ["1", "true"] {
            let listen = Listen::from_env(
                env(&[("MCP_AUTH_DISABLED", value)]),
                &AllowedHosts::Loopback,
            )
            .unwrap();
            assert_eq!(listen, Listen::LoopbackUnauthenticated);
            assert_eq!(listen.address(), "127.0.0.1");
        }
    }

    #[test]
    fn disabled_auth_is_refused_off_loopback_and_on_lambda() {
        let disabled = ("MCP_AUTH_DISABLED", "1");
        for (vars, hosts) in [
            (vec![disabled], AllowedHosts::Any),
            (vec![disabled], AllowedHosts::List(vec!["a.test".into()])),
            (
                vec![disabled, ("AWS_LAMBDA_FUNCTION_NAME", "f")],
                AllowedHosts::Loopback,
            ),
        ] {
            assert!(Listen::from_env(env(&vars), &hosts).is_err(), "{vars:?}");
        }
    }

    #[test]
    fn max_skills_bytes_defaults_to_30_percent_of_lambda_memory() {
        let vars = [("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "256")];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 76 << 20);
        let vars = [("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "1024")];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 307 << 20);
    }

    #[test]
    fn max_skills_bytes_is_unlimited_outside_lambda() {
        assert_eq!(max_skills_bytes(env(&[])).unwrap(), u64::MAX);
    }

    #[test]
    fn max_skills_bytes_is_overridden_by_skills_max_mb() {
        let vars = [
            ("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "1024"),
            ("SKILLS_MAX_MB", "50"),
        ];
        assert_eq!(max_skills_bytes(env(&vars)).unwrap(), 50 << 20);
    }

    #[test]
    fn max_skills_bytes_must_be_a_positive_integer() {
        for max in ["0", "abc", "-1"] {
            let err = format!(
                "{:#}",
                max_skills_bytes(env(&[("SKILLS_MAX_MB", max)])).unwrap_err()
            );
            assert!(err.contains("SKILLS_MAX_MB"), "{max}: {err}");
        }
    }

    fn archives(vars: &[(&str, &str)]) -> anyhow::Result<Archives> {
        archives_from_env(env(vars))
    }

    #[test]
    fn one_s3_uri_is_a_single_archive() {
        assert_eq!(
            archives(&[("SKILLS_S3_URI", "s3://b/k.tgz")]).unwrap(),
            Archives::S3 {
                uris: vec!["s3://b/k.tgz".into()],
                multi: false
            }
        );
    }

    #[test]
    fn s3_uris_are_a_list_in_multi_mode() {
        assert_eq!(
            archives(&[("SKILLS_S3_URIS", "s3://b/a.tgz, s3://b/b.tgz")]).unwrap(),
            Archives::S3 {
                uris: vec!["s3://b/a.tgz".into(), "s3://b/b.tgz".into()],
                multi: true
            }
        );
    }

    #[test]
    fn s3_wins_over_directories_and_directories_default_to_skills() {
        let both = [("SKILLS_S3_URI", "s3://b/k"), ("SKILLS_DIR", "x")];
        assert!(matches!(archives(&both).unwrap(), Archives::S3 { .. }));
        assert_eq!(
            archives(&[]).unwrap(),
            Archives::Dirs {
                dirs: vec![PathBuf::from("./skills")],
                multi: false
            }
        );
        assert_eq!(
            archives(&[("SKILLS_DIRS", "a,b")]).unwrap(),
            Archives::Dirs {
                dirs: vec![PathBuf::from("a"), PathBuf::from("b")],
                multi: true
            }
        );
    }

    #[test]
    fn singular_and_plural_variables_exclude_each_other() {
        for (one, many) in [
            ("SKILLS_S3_URI", "SKILLS_S3_URIS"),
            ("SKILLS_DIR", "SKILLS_DIRS"),
        ] {
            let err = format!("{:#}", archives(&[(one, "x"), (many, "y")]).unwrap_err());
            assert_eq!(err, format!("set only one of {one}, {many}"));
        }
        let err = format!(
            "{:#}",
            archives(&[("SKILLS_S3_URIS", "x"), ("SKILLS_S3_PREFIX", "y")]).unwrap_err()
        );
        assert_eq!(err, "set only one of SKILLS_S3_URIS, SKILLS_S3_PREFIX");
    }

    #[test]
    fn an_s3_prefix_is_discovered() {
        assert_eq!(
            archives(&[
                ("SKILLS_S3_PREFIX", "s3://b/skillsets/"),
                ("SKILLS_DIR", "x")
            ])
            .unwrap(),
            Archives::S3Prefix {
                uri: "s3://b/skillsets/".into()
            }
        );
    }
}
