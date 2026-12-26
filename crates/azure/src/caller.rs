//! Who APIM's `<validate-jwt>` policy let through, for the usage logs.
//!
//! Because `<authentication-managed-identity>` overwrites `Authorization`
//! before the request reaches the custom handler, `ApimCallerExtractor` reads
//! dedicated headers set by APIM with `exists-action="override"`.

use axum::http::HeaderMap;
use skills_server_core::{Caller, CallerExtractor};

const HEADER_SUB: &str = "x-caller-sub";
const HEADER_OID: &str = "x-caller-oid";
const HEADER_USERNAME: &str = "x-caller-username";

/// Extracts verified JWT claims forwarded by APIM in `x-caller-*` headers.
#[derive(Debug, Default, Clone, Copy)]
pub struct ApimCallerExtractor;

impl CallerExtractor for ApimCallerExtractor {
    fn extract(&self, headers: &HeaderMap) -> Caller {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Caller {
            sub: header(HEADER_SUB),
            oid: header(HEADER_OID),
            username: header(HEADER_USERNAME),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn reads_apim_caller_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_SUB, HeaderValue::from_static("s-1"));
        headers.insert(HEADER_OID, HeaderValue::from_static("o-1"));
        headers.insert(HEADER_USERNAME, HeaderValue::from_static("a@b.test"));
        assert_eq!(
            ApimCallerExtractor.extract(&headers),
            Caller {
                sub: Some("s-1".into()),
                oid: Some("o-1".into()),
                username: Some("a@b.test".into()),
            }
        );
    }

    #[test]
    fn empty_missing_or_non_utf8_headers_are_unknown() {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_SUB, HeaderValue::from_static(""));
        headers.insert(HEADER_OID, HeaderValue::from_bytes(&[0xff]).unwrap());
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer apim-managed-identity"),
        );
        headers.insert(
            "x-ms-client-principal",
            HeaderValue::from_static("base64-principal"),
        );
        assert_eq!(ApimCallerExtractor.extract(&headers), Caller::default());
    }

    #[test]
    fn partial_headers_keep_present_values() {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_OID, HeaderValue::from_static("o-only"));
        assert_eq!(
            ApimCallerExtractor.extract(&headers),
            Caller {
                sub: None,
                oid: Some("o-only".into()),
                username: None,
            }
        );
    }
}
