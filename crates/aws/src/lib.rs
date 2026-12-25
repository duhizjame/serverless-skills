//! AWS Lambda adapters for `skills-server-core`: S3 skill sources, API Gateway
//! caller extraction, and the Lambda buffered proxy response limit.

mod caller;
mod s3;

pub use crate::caller::LambdaCallerExtractor;
pub use crate::s3::{S3Prefix, S3Source};

/// Largest bundle the Lambda binary offers. A Lambda proxy response caps a
/// buffered response at 6 MB, and base64 makes the body a third larger.
pub const MAX_BUNDLE_BYTES: u64 = 4_500_000;
