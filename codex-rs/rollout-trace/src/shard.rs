use std::path::Path;

use anyhow::Result;
use anyhow::bail;

use crate::RawPayloadRef;
use crate::TRACE_BUNDLES_UNSUPPORTED;

/// Compatibility type for the unsupported diagnostic payload reader.
#[non_exhaustive]
pub struct PayloadReader;

impl PayloadReader {
    pub fn new(_bundle: impl AsRef<Path>) -> Self {
        Self
    }

    pub fn read(&mut self, _payload: &RawPayloadRef) -> Result<&[u8]> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn read_prefix(&mut self, _payload: &RawPayloadRef) -> Result<&[u8]> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn read_json(&mut self, _payload: &RawPayloadRef) -> Result<serde_json::Value> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }
}
