//! Who the API Gateway JWT authorizer let through, for the usage logs. The
//! gateway has already decided; nothing here checks a credential.

use axum::http::HeaderMap;
use serde_json::Value;
use skills_server_core::{Caller, CallerExtractor};

/// Header that Lambda Web Adapter fills with the API Gateway request context.
const CONTEXT_HEADER: &str = "x-amzn-request-context";

/// Extracts verified JWT claims from Lambda Web Adapter's
/// `x-amzn-request-context` header.
#[derive(Debug, Default, Clone, Copy)]
pub struct LambdaCallerExtractor;

impl LambdaCallerExtractor {
    /// Read `authorizer.jwt.claims` of an HTTP API request context. Anything
    /// missing or malformed gives an unknown caller.
    fn from_context(context: &str) -> Caller {
        let value: Value = serde_json::from_str(context).unwrap_or_default();
        let claim = |name: &str| {
            value["authorizer"]["jwt"]["claims"][name]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Caller {
            sub: claim("sub"),
            oid: claim("oid"),
            username: claim("preferred_username"),
        }
    }
}

impl CallerExtractor for LambdaCallerExtractor {
    fn extract(&self, headers: &HeaderMap) -> Caller {
        headers
            .get(CONTEXT_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(Self::from_context)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_jwt_claims() {
        let context = r#"{"authorizer":{"jwt":{"claims":{"sub":"s-1","oid":"o-1","preferred_username":"a@b.test","scp":"skills.read"}}}}"#;
        assert_eq!(
            LambdaCallerExtractor::from_context(context),
            Caller {
                sub: Some("s-1".into()),
                oid: Some("o-1".into()),
                username: Some("a@b.test".into()),
            }
        );
    }

    #[test]
    fn a_missing_or_broken_context_is_unknown() {
        for context in ["", "not json", "{}", r#"{"authorizer":{"jwt":{}}}"#] {
            assert_eq!(
                LambdaCallerExtractor::from_context(context),
                Caller::default(),
                "{context:?}"
            );
        }
    }
}
