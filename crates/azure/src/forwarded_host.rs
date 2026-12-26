//! Preserves the public APIM hostname delivered in `X-Forwarded-Host`.
//!
//! Azure Functions Flex Consumption returns `404` when APIM overrides `Host`
//! directly, so APIM sends `Host: <func>.azurewebsites.net` and overrides
//! `X-Forwarded-Host: <apim>.azure-api.net`. This middleware copies a single
//! `X-Forwarded-Host` into `Host` so `skills-server-core` and `rmcp` both
//! validate the public hostname without changing core or affecting AWS.

use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

const X_FORWARDED_HOST: &str = "x-forwarded-host";

/// Copy a single `X-Forwarded-Host` header into `Host`. Reject duplicate
/// `X-Forwarded-Host` headers with `400 Bad Request`; leave `Host` untouched
/// when absent so `MCP_ALLOWED_HOSTS` fails closed.
pub async fn apply_forwarded_host(mut req: Request, next: Next) -> Response {
    match rewrite_host(req.headers_mut()) {
        Ok(()) => next.run(req).await,
        Err(status) => {
            tracing::warn!(
                status = status.as_u16(),
                "request refused: duplicate X-Forwarded-Host"
            );
            status.into_response()
        }
    }
}

fn rewrite_host(headers: &mut HeaderMap) -> Result<(), StatusCode> {
    let mut values = headers.get_all(X_FORWARDED_HOST).iter();
    let Some(first) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let host = first.clone();
    headers.insert(header::HOST, host);
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn single_forwarded_host_overwrites_host() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            HeaderValue::from_static("fn.azurewebsites.net"),
        );
        headers.insert(
            X_FORWARDED_HOST,
            HeaderValue::from_static("gw.azure-api.net"),
        );
        rewrite_host(&mut headers).unwrap();
        assert_eq!(headers.get(header::HOST).unwrap(), "gw.azure-api.net");
    }

    #[test]
    fn absent_forwarded_host_leaves_host_untouched() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            HeaderValue::from_static("fn.azurewebsites.net"),
        );
        rewrite_host(&mut headers).unwrap();
        assert_eq!(headers.get(header::HOST).unwrap(), "fn.azurewebsites.net");
    }

    #[test]
    fn duplicate_forwarded_host_returns_bad_request() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::HOST,
            HeaderValue::from_static("fn.azurewebsites.net"),
        );
        headers.append(
            X_FORWARDED_HOST,
            HeaderValue::from_static("a.azure-api.net"),
        );
        headers.append(
            X_FORWARDED_HOST,
            HeaderValue::from_static("b.azure-api.net"),
        );
        assert_eq!(rewrite_host(&mut headers), Err(StatusCode::BAD_REQUEST));
        assert_eq!(headers.get(header::HOST).unwrap(), "fn.azurewebsites.net");
    }
}
