//! Channel-backed cloud client. Requests and retained replies stay on one owner;
//! events are drained independently so a foreground request cannot block its response.

use crate::AppServerEvent;
use crate::RequestResult;
use crate::TypedRequestError;
use codex_app_server_protocol::ClientNotification;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::Result as JsonRpcResult;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadSetNameParams;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnStartParams;
use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

/// Rejection from the original network policy during Cloud recovery.
pub const CLOUD_RECOVERY_NETWORK_BLOCKED: &str =
    "The current network policy blocks cloud reconnection.";

pub(super) const MAX_RECOVERY_BACKOFF: Duration = Duration::from_secs(30);

/// A local project's GitHub origins to provision in the default cloud environment.
/// Callers must supply credential-free origin URLs; this client does not inspect local Git state.
#[derive(Clone)]
pub struct ProjectEnvironment {
    pub name: String,
    pub origin_urls: Vec<String>,
    /// Working directory inside the managed environment, when a project selects one.
    pub cwd: Option<String>,
}

/// An explicit saved environment or the default environment with a project checkout.
#[derive(Clone, Debug)]
pub enum EnvironmentSelection {
    Saved(String),
    Project(ProjectEnvironment),
}

impl std::fmt::Debug for ProjectEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProjectEnvironment([redacted])")
    }
}

/// A saved environment available to the current Cloud account.
#[derive(Clone, Debug, serde::Deserialize, PartialEq, Eq)]
pub struct SavedEnvironment {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub workspace_shared: bool,
}

/// Operations the cloud worker must handle without forwarding to another backend.
/// Unsupported operations must return an explicit error; they must not claim success.
pub enum CloudOperation {
    Request(Box<ClientRequest>),
    /// Opens a provisional attachment and serves its initial history on a scoped channel.
    PrepareThreadResume {
        request_id: RequestId,
        params: Box<codex_app_server_protocol::ThreadResumeParams>,
        history: mpsc::Receiver<CloudCommand>,
    },
    /// Sent on the scoped channel after the caller has prepared the replacement view.
    CommitPreparedResume,
    /// Environment selection stays on the private transport, outside the app-server wire.
    StartThreadWithEnvironment {
        request_id: RequestId,
        params: Box<codex_app_server_protocol::ThreadStartParams>,
        environment: EnvironmentSelection,
    },
    SubmitUserMessage(Box<TurnStartParams>),
    /// Apply the result of a name write that already succeeded outside the command queue.
    ThreadNameSaved(ThreadSetNameParams),
    /// Navigation may release this attachment only if it has no live turn.
    UnsubscribeIfIdle {
        thread_id: String,
        identified: oneshot::Sender<String>,
    },
    ResumeDisconnectedThread {
        thread_id: String,
        require_history: bool,
        timeout: Duration,
        dispatched: oneshot::Sender<()>,
        release: oneshot::Receiver<oneshot::Sender<io::Result<()>>>,
    },
    Notify(ClientNotification),
    Resolve {
        request_id: RequestId,
        result: JsonRpcResult,
    },
    Reject {
        request_id: RequestId,
        error: JSONRPCErrorError,
    },
    Shutdown,
}

/// One server-decided admission, not completion. A duplicate carries identity
/// only; read history or observe the reply stream before inferring its status.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum CloudUserMessageReceipt {
    Started(Turn),
    Steered(Turn),
    Duplicate { turn_id: Option<String> },
}

/// An operation and its single response. Dropping a caller does not undo admission;
/// cloud workers must not retry mutations when the receiver has gone away.
pub struct CloudCommand {
    pub operation: CloudOperation,
    pub response: oneshot::Sender<io::Result<RequestResult>>,
}

/// Allows the worker to install a held stream after the caller reads its history.
/// Dropping the token cancels that replacement.
pub struct CloudRecoveryRelease {
    release: oneshot::Sender<oneshot::Sender<io::Result<()>>>,
    timeout: Duration,
}

impl CloudRecoveryRelease {
    pub async fn install(self) -> io::Result<()> {
        let (ack, mut installed) = oneshot::channel();
        let closed = || io::Error::new(io::ErrorKind::BrokenPipe, "Cloud reconnection expired.");
        self.release.send(ack).map_err(|_| closed())?;
        let response = match tokio::time::timeout(self.timeout, &mut installed).await {
            Ok(result) => return result.map_err(|_| closed())?,
            Err(_) => {
                installed.close();
                installed.try_recv().ok()
            }
        };
        response.unwrap_or_else(|| Err(io::ErrorKind::TimedOut.into()))
    }
}

/// The scoped worker retired while a direct history read was outstanding.
#[derive(Debug, thiserror::Error)]
#[error("Prepared Cloud resume ended.")]
pub struct PreparedResumeEnded;

#[derive(Clone)]
pub struct CloudRequestHandle {
    pub(super) attached: Arc<AtomicBool>,
    commands: mpsc::Sender<CloudCommand>,
}

pub struct CloudClient {
    handle: CloudRequestHandle,
    events: mpsc::UnboundedReceiver<AppServerEvent>,
}

impl CloudClient {
    /// Creates a cloud transport. The owner must drain commands and stop when
    /// its receiver closes. Event delivery is independent of request completion,
    /// matching conventional transports; cloud workers must bound remote payloads.
    pub fn channel(
        capacity: usize,
    ) -> (
        Self,
        mpsc::Receiver<CloudCommand>,
        mpsc::UnboundedSender<AppServerEvent>,
    ) {
        let (commands, receiver) = mpsc::channel(capacity.max(1));
        let (events, event_receiver) = mpsc::unbounded_channel();
        (
            Self {
                handle: CloudRequestHandle {
                    commands,
                    attached: Default::default(),
                },
                events: event_receiver,
            },
            receiver,
            events,
        )
    }

    pub(crate) fn request_handle(&self) -> CloudRequestHandle {
        self.handle.clone()
    }

    pub(crate) async fn next_event(&mut self) -> Option<AppServerEvent> {
        self.events.recv().await
    }

    pub(crate) async fn request(&self, request: ClientRequest) -> io::Result<RequestResult> {
        self.handle.request(request).await
    }

    pub(crate) async fn notify(&self, notification: ClientNotification) -> io::Result<()> {
        self.handle.unit(CloudOperation::Notify(notification)).await
    }

    pub(crate) async fn resolve_server_request(
        &self,
        request_id: RequestId,
        result: JsonRpcResult,
    ) -> io::Result<()> {
        self.handle.resolve_server_request(request_id, result).await
    }

    pub(crate) async fn reject_server_request(
        &self,
        request_id: RequestId,
        error: JSONRPCErrorError,
    ) -> io::Result<()> {
        self.handle.reject_server_request(request_id, error).await
    }

    pub(crate) async fn shutdown(self) -> io::Result<()> {
        tokio::time::timeout(
            crate::SHUTDOWN_TIMEOUT,
            self.handle.unit(CloudOperation::Shutdown),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "cloud backend shutdown timed out"))?
    }
}

impl CloudRequestHandle {
    /// Whether the worker has an installed reply stream that can deliver inventory updates.
    pub fn has_attachment(&self) -> bool {
        self.attached.load(Ordering::Relaxed) && !self.commands.is_closed()
    }

    pub async fn generate_thread_title(
        &self,
        _model: &str,
        _effort: Option<codex_protocol::openai_models::ReasoningEffort>,
        _prompt: String,
        _schema: serde_json::Value,
    ) -> color_eyre::Result<String> {
        color_eyre::eyre::bail!(crate::cloud_backend::UNSUPPORTED);
    }

    pub async fn read_native_thread_name(
        &self,
        _thread_id: &str,
    ) -> Option<io::Result<Option<String>>> {
        None
    }

    pub async fn save_native_thread_name(
        &self,
        _params: ThreadSetNameParams,
    ) -> Option<color_eyre::Result<()>> {
        None
    }

    pub fn reconnect_idle_thread(&self, _thread_id: &str) -> bool {
        false
    }

    pub async fn resume_disconnected_thread(
        &self,
        thread_id: String,
        require_history: bool,
        timeout: Duration,
    ) -> Result<(Option<ThreadResumeResponse>, CloudRecoveryRelease), TypedRequestError> {
        let (release, held) = oneshot::channel();
        let (dispatched, dispatch) = oneshot::channel();
        let request = self.send(CloudOperation::ResumeDisconnectedThread {
            thread_id,
            require_history,
            timeout,
            dispatched,
            release: held,
        });
        // Bound time in the queue separately so it cannot eat into the
        // worker's backoff and Attach budget. Prefer a ready response on expiry.
        let watchdog = async {
            if tokio::time::timeout(timeout, dispatch).await.is_ok() {
                tokio::time::sleep(timeout.saturating_add(MAX_RECOVERY_BACKOFF)).await;
            }
        };
        let response = tokio::select! {
            biased;
            result = request => result,
            () = watchdog => Err(io::ErrorKind::TimedOut.into()),
        };
        let settings: Option<ThreadResumeResponse> =
            crate::decode_typed_response("thread/resume", response)?;
        Ok((settings, CloudRecoveryRelease { release, timeout }))
    }

    pub fn model_catalog_is_current(&self) -> bool {
        true
    }

    pub async fn list_saved_environments(&self) -> io::Result<Vec<SavedEnvironment>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            crate::cloud_backend::UNSUPPORTED,
        ))
    }

    pub(crate) async fn start_thread_with_environment(
        &self,
        request_id: RequestId,
        params: codex_app_server_protocol::ThreadStartParams,
        environment: EnvironmentSelection,
    ) -> io::Result<RequestResult> {
        self.send(CloudOperation::StartThreadWithEnvironment {
            request_id,
            params: Box::new(params),
            environment,
        })
        .await
    }

    /// Submit once with a stable message ID and saved thread settings. The server
    /// starts or steers; an error can mean admission is unknown. Never auto-resend.
    pub async fn submit_user_message(
        &self,
        params: TurnStartParams,
    ) -> Result<CloudUserMessageReceipt, TypedRequestError> {
        let response = self
            .send(CloudOperation::SubmitUserMessage(Box::new(params)))
            .await;
        crate::decode_typed_response("cloud/submitUserMessage", response)
    }

    /// Returns the activation snapshot and a handle restricted to this resume's history.
    /// Dropping the scoped handle without committing discards the new attachment.
    pub async fn prepare_thread_resume(
        &self,
        request_id: RequestId,
        params: codex_app_server_protocol::ThreadResumeParams,
    ) -> Result<(codex_app_server_protocol::ThreadResumeResponse, Self), TypedRequestError> {
        let (commands, history) = mpsc::channel(/*capacity*/ 1);
        let response = self
            .send(CloudOperation::PrepareThreadResume {
                request_id,
                params: Box::new(params),
                history,
            })
            .await;
        let snapshot = crate::decode_typed_response("thread/resume", response)?;
        Ok((
            snapshot,
            Self {
                commands,
                attached: self.attached.clone(),
            },
        ))
    }

    /// Installs the prepared attachment and reports whether its existing reply stream continued.
    pub async fn commit_prepared_resume(&self) -> Result<bool, TypedRequestError> {
        let response = self.send(CloudOperation::CommitPreparedResume).await;
        let reused: Option<bool> = crate::decode_typed_response("thread/resume", response)?;
        Ok(reused.unwrap_or_default())
    }

    /// Returns a receiver when navigation retains the attachment. It identifies the
    /// live turn as soon as known, or closes if the attachment is released first.
    pub async fn unsubscribe_if_idle(
        &self,
        thread_id: String,
    ) -> io::Result<Option<oneshot::Receiver<String>>> {
        let (identified, receiver) = oneshot::channel();
        let value = self
            .send(CloudOperation::UnsubscribeIfIdle {
                thread_id,
                identified,
            })
            .await?
            .map_err(|error| io::Error::other(error.message))?;
        let retained: Option<bool> = serde_json::from_value(value).map_err(io::Error::other)?;
        Ok(retained.unwrap_or_default().then_some(receiver))
    }

    async fn send(&self, operation: CloudOperation) -> io::Result<RequestResult> {
        let (response, result) = oneshot::channel();
        self.commands
            .send(CloudCommand {
                operation,
                response,
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "cloud backend is closed"))?;
        result.await.map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "cloud backend dropped its response",
            )
        })?
    }

    async fn unit(&self, operation: CloudOperation) -> io::Result<()> {
        self.send(operation)
            .await?
            .map(|_| ())
            .map_err(|error| io::Error::other(error.message))
    }

    pub(crate) async fn request(&self, request: ClientRequest) -> io::Result<RequestResult> {
        self.send(CloudOperation::Request(Box::new(request))).await
    }

    pub(crate) async fn resolve_server_request(
        &self,
        request_id: RequestId,
        result: JsonRpcResult,
    ) -> io::Result<()> {
        self.unit(CloudOperation::Resolve { request_id, result })
            .await
    }

    pub(crate) async fn reject_server_request(
        &self,
        request_id: RequestId,
        error: JSONRPCErrorError,
    ) -> io::Result<()> {
        self.unit(CloudOperation::Reject { request_id, error })
            .await
    }
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
