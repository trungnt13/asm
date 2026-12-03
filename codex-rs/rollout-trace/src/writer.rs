use std::path::Path;

use anyhow::Result;
use anyhow::bail;
use serde::Serialize;

use crate::AgentThreadId;
use crate::RawPayloadKind;
use crate::RawPayloadRef;
use crate::RawTraceEvent;
use crate::RawTraceEventContext;
use crate::RawTraceEventPayload;
use crate::TRACE_BUNDLES_UNSUPPORTED;

/// Logical bytes per new body, and physical bytes for all files in one recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceCaptureLimits {
    /// Maximum uncompressed bytes retained from a single body or separated value.
    pub max_payload_bytes: usize,
    /// Maximum bytes on disk for the manifest, event log, and compressed payload shards.
    pub max_bytes: u64,
}

impl Default for TraceCaptureLimits {
    fn default() -> Self {
        Self {
            max_payload_bytes: 64 << 20,
            max_bytes: 256 << 20,
        }
    }
}

/// Compatibility type for the unsupported diagnostic bundle writer.
#[derive(Debug)]
#[non_exhaustive]
pub struct TraceWriter;

impl TraceWriter {
    pub fn create(
        _bundle_dir: impl AsRef<Path>,
        _trace_id: String,
        _rollout_id: String,
        _root_thread_id: AgentThreadId,
    ) -> Result<Self> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn write_json_payload(
        &self,
        _kind: RawPayloadKind,
        _value: &impl Serialize,
    ) -> Result<RawPayloadRef> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn append(&self, _payload: RawTraceEventPayload) -> Result<RawTraceEvent> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn append_with_context(
        &self,
        _context: RawTraceEventContext,
        _payload: RawTraceEventPayload,
    ) -> Result<RawTraceEvent> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }

    pub fn flush(&self) -> Result<()> {
        bail!(TRACE_BUNDLES_UNSUPPORTED)
    }
}
