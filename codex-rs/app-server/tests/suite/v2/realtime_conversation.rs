use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ThreadRealtimeListVoicesParams;
use pretty_assertions::assert_eq;
use std::time::Duration;
use tokio::time::timeout;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn realtime_list_voices_returns_unsupported() -> Result<()> {
    let mut app_server = TestAppServer::builder().build_initialized().await?;
    let request_id = app_server
        .send_thread_realtime_list_voices_request(ThreadRealtimeListVoicesParams {})
        .await?;
    let error = timeout(
        DEFAULT_TIMEOUT,
        app_server.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert_eq!(
        error.error,
        JSONRPCErrorError {
            code: -32601,
            message: "Realtime conversations are not supported in ASM".to_string(),
            data: None,
        }
    );
    Ok(())
}
