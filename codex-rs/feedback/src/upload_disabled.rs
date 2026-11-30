use std::collections::BTreeMap;
use std::convert::Infallible;

use anyhow::Result;
use codex_http_client::HttpClientFactory;
use codex_protocol::protocol::SessionSource;

use crate::FeedbackAttachment;
use crate::FeedbackDelivery;
use crate::FeedbackSnapshot;
use crate::FeedbackUploadOptions;

const UPLOAD_DISABLED: &str = "Sentry feedback upload is not enabled in this build";

pub struct FeedbackTransport {
    unavailable: Infallible,
}

impl FeedbackTransport {
    pub fn new(_http_client_factory: HttpClientFactory) -> Result<Self> {
        anyhow::bail!(UPLOAD_DISABLED)
    }

    pub async fn send(&self, _envelope: Vec<u8>) -> FeedbackDelivery {
        match self.unavailable {}
    }
}

impl FeedbackSnapshot {
    pub async fn upload_feedback(
        &self,
        _options: FeedbackUploadOptions<'_>,
        _http_client_factory: &HttpClientFactory,
    ) -> Result<()> {
        anyhow::bail!(UPLOAD_DISABLED)
    }

    pub fn prepare_report_event(
        &self,
        _report_id: &str,
        _classification: &str,
        _reason: Option<&str>,
        _tags: Option<&BTreeMap<String, String>>,
        _session_source: Option<&SessionSource>,
    ) -> Result<Vec<u8>> {
        anyhow::bail!(UPLOAD_DISABLED)
    }
}

pub fn prepare_report_attachment(
    _report_id: &str,
    _attachment: FeedbackAttachment,
) -> Result<Vec<u8>> {
    anyhow::bail!(UPLOAD_DISABLED)
}
