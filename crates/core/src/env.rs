//! Pure environment-variable parsing helpers shared by cloud binaries, plus
//! graceful-shutdown handling. Functions accept a lookup closure and never read
//! `std::env` directly.

use std::num::NonZeroU64;

use anyhow::Context;

use crate::{BundleConfig, EntraConfig, MAX_ARCHIVES, SigningKey};

const LOGIN_URL: &str = "https://login.microsoftonline.com";
const ENTRA_VARS: [&str; 2] = ["ENTRA_TENANT_ID", "ENTRA_SCOPE"];

/// Default lifetime in seconds for signed bundle download URLs.
pub const DEFAULT_BUNDLE_URL_TTL_SECS: u64 = 300;

/// Build [`BundleConfig`] from `BUNDLE_SIGNING_KEY` (required) and
/// `BUNDLE_URL_TTL_SECS`, read via `var`.
pub fn bundle_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<BundleConfig> {
    let key = var("BUNDLE_SIGNING_KEY").context("BUNDLE_SIGNING_KEY must be set")?;
    let key = SigningKey::new(key).context("BUNDLE_SIGNING_KEY is invalid")?;
    let ttl_secs = env_u64(var, "BUNDLE_URL_TTL_SECS", DEFAULT_BUNDLE_URL_TTL_SECS)?;
    let ttl_secs = NonZeroU64::new(ttl_secs).context("BUNDLE_URL_TTL_SECS must be above 0")?;
    Ok(BundleConfig { key, ttl_secs })
}

/// `None` when no `ENTRA_*` var is set; an error when only some are.
pub fn entra_from_env(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<EntraConfig>> {
    let values = ENTRA_VARS.map(var);
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(tenant), Some(scope)] = values.clone() else {
        let missing: Vec<&str> = ENTRA_VARS
            .iter()
            .zip(&values)
            .filter_map(|(name, value)| value.is_none().then_some(*name))
            .collect();
        anyhow::bail!("incomplete Entra config, missing: {}", missing.join(", "));
    };
    let tenant = tenant.trim();
    Ok(Some(EntraConfig {
        authorize_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/authorize"),
        token_url: format!("{LOGIN_URL}/{tenant}/oauth2/v2.0/token"),
        scope: scope.trim().into(),
    }))
}

/// Parse a comma-separated list with no empty entry, no duplicate and at most
/// [`MAX_ARCHIVES`] entries.
pub fn parse_list(name: &str, value: &str) -> anyhow::Result<Vec<String>> {
    let entries: Vec<String> = value.split(',').map(|e| e.trim().to_owned()).collect();
    anyhow::ensure!(
        entries.iter().all(|e| !e.is_empty()),
        "{name} has an empty entry: {value:?}"
    );
    anyhow::ensure!(
        entries.len() <= MAX_ARCHIVES,
        "{name} lists {} archives, the most is {MAX_ARCHIVES}",
        entries.len()
    );
    for (i, entry) in entries.iter().enumerate() {
        anyhow::ensure!(
            !entries[..i].contains(entry),
            "{name} lists {entry:?} twice"
        );
    }
    Ok(entries)
}

/// Read an unsigned integer env var via `var`, falling back to `default` when
/// absent.
pub fn env_u64(
    var: impl Fn(&str) -> Option<String>,
    name: &str,
    default: u64,
) -> anyhow::Result<u64> {
    var(name).map_or(Ok(default), |v| {
        v.trim()
            .parse()
            .with_context(|| format!("{name} must be an integer, got {v:?}"))
    })
}

/// Wait for `Ctrl-C` or (on Unix) `SIGTERM`.
pub async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
    tracing::info!("shutting down");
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
    fn no_entra_vars_mount_no_oauth_routes() {
        assert!(entra_from_env(env(&[])).unwrap().is_none());
    }

    #[test]
    fn partial_entra_config_names_the_missing_var() {
        let err = entra_from_env(env(&[("ENTRA_TENANT_ID", "tid")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ENTRA_SCOPE"), "{err}");
        assert!(!err.contains("ENTRA_TENANT_ID"), "{err}");
        let err = entra_from_env(env(&[("ENTRA_SCOPE", "s")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("ENTRA_TENANT_ID"), "{err}");
    }

    #[test]
    fn entra_urls_are_derived_from_the_tenant() {
        let vars = [
            ("ENTRA_TENANT_ID", "tid"),
            ("ENTRA_SCOPE", "api://cid/skills.read"),
        ];
        let entra = entra_from_env(env(&vars)).unwrap().unwrap();
        assert_eq!(
            entra.authorize_url,
            "https://login.microsoftonline.com/tid/oauth2/v2.0/authorize"
        );
        assert_eq!(
            entra.token_url,
            "https://login.microsoftonline.com/tid/oauth2/v2.0/token"
        );
        assert_eq!(entra.scope, "api://cid/skills.read");
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn bundle(vars: &[(&str, &str)]) -> anyhow::Result<BundleConfig> {
        bundle_from_env(env(vars))
    }

    #[test]
    fn bundle_key_is_required() {
        for vars in [&[][..], &[("BUNDLE_SIGNING_KEY", "")][..]] {
            let err = bundle(vars).unwrap_err().to_string();
            assert!(err.contains("BUNDLE_SIGNING_KEY"), "{err}");
        }
    }

    #[test]
    fn bundle_key_must_have_32_bytes() {
        let err = format!(
            "{:#}",
            bundle(&[("BUNDLE_SIGNING_KEY", "short")]).unwrap_err()
        );
        assert!(err.contains("BUNDLE_SIGNING_KEY"), "{err}");
    }

    #[test]
    fn bundle_ttl_defaults_to_300() {
        let cfg = bundle(&[("BUNDLE_SIGNING_KEY", KEY)]).unwrap();
        assert_eq!(cfg.ttl_secs.get(), 300);
        let cfg = bundle(&[("BUNDLE_SIGNING_KEY", KEY), ("BUNDLE_URL_TTL_SECS", "60")]).unwrap();
        assert_eq!(cfg.ttl_secs.get(), 60);
    }

    #[test]
    fn bundle_ttl_must_be_a_positive_integer() {
        for ttl in ["0", "abc", "-1", "1.5"] {
            let err = bundle(&[("BUNDLE_SIGNING_KEY", KEY), ("BUNDLE_URL_TTL_SECS", ttl)])
                .unwrap_err()
                .to_string();
            assert!(err.contains("BUNDLE_URL_TTL_SECS"), "{ttl}: {err}");
        }
    }

    #[test]
    fn archive_lists_refuse_empty_entries_duplicates_and_too_many() {
        let err = |list: &str| format!("{:#}", parse_list("V", list).unwrap_err());
        assert!(err("a,,b").contains("empty entry"));
        assert!(err("a,").contains("empty entry"));
        assert!(err("a, b ,a").contains("\"a\" twice"));
        let many: Vec<String> = (0..17).map(|i| format!("s3://b/{i}")).collect();
        assert!(err(&many.join(",")).contains("the most is 16"));
        assert_eq!(parse_list("V", "a , b").unwrap(), ["a", "b"]);
    }
}
