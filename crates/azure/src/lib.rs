//! Azure Functions adapters for `skills-server-core`: Azure Blob Storage skill
//! sources, APIM caller extraction, `X-Forwarded-Host` preservation, and the
//! bundle size limit.

mod blob;
mod caller;
mod forwarded_host;

pub use crate::blob::{BlobAuth, BlobPrefix, BlobSource};
pub use crate::caller::ApimCallerExtractor;
pub use crate::forwarded_host::apply_forwarded_host;

/// Largest bundle the Azure binary offers: 16 MiB, matching `rmcp`'s
/// `skills-fs` per-skill limit. Flex Consumption caps HTTP responses at 100 MB,
/// and APIM Consumption passes responses through without buffering.
pub const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
