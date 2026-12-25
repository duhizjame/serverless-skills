//! Who the gateway let through, for the usage logs. The gateway has already
//! checked the credential; nothing here validates a token.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::HeaderMap,
    middleware::Next,
    response::Response,
};

/// The caller identity extracted from gateway headers, stored in the request
/// extensions for usage logs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    /// The `sub` claim.
    pub sub: Option<String>,
    /// The Entra `oid` claim.
    pub oid: Option<String>,
    /// The Entra `preferred_username` claim.
    pub username: Option<String>,
}

/// Reads the verified caller identity from incoming gateway headers.
pub trait CallerExtractor: Send + Sync + 'static {
    /// Return the caller for this request, or [`Caller::default`] if absent or
    /// malformed.
    fn extract(&self, headers: &HeaderMap) -> Caller;
}

/// Middleware: record the caller identity from the configured
/// [`CallerExtractor`].
pub(crate) async fn record_caller(
    State(extractor): State<Arc<dyn CallerExtractor>>,
    mut req: Request,
    next: Next,
) -> Response {
    let caller = extractor.extract(req.headers());
    req.extensions_mut().insert(caller);
    next.run(req).await
}
