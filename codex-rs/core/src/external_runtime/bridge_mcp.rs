use axum::Json;
use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::Value;
use serde_json::json;

use super::BridgeState;
use super::MAX_IMAGE_RESULT_BYTES;
use super::dispatch_tool;
use super::tool_inventory;

pub(super) const CODE_MODE_TOOLS: [&str; 2] = [
    codex_code_mode::PUBLIC_TOOL_NAME,
    codex_code_mode::WAIT_TOOL_NAME,
];

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn serve_request(state: &BridgeState, bytes: &[u8]) -> Response {
    let request: Value = match serde_json::from_slice::<Value>(bytes) {
        Ok(request) if request["jsonrpc"] == "2.0" && request["method"].is_string() => request,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(id) = request.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.as_str().is_some_and(|id| id.len() <= 1024) || id.is_i64() || id.is_u64()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let server = json!({"name":"asm","version":env!("CARGO_PKG_VERSION")});
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":server,
        }),
        "tools/list" => tool_inventory(state).await,
        "tools/call" => {
            let params = &request["params"];
            if !params["name"]
                .as_str()
                .is_some_and(|name| CODE_MODE_TOOLS.contains(&name))
            {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let response = dispatch_tool(state, params.clone()).await;
            let status = response.status();
            let body = to_bytes(response.into_body(), MAX_IMAGE_RESULT_BYTES).await;
            match body {
                Ok(body) if status.is_success() => {
                    serde_json::from_slice(&body).unwrap_or_default()
                }
                _ => {
                    json!({"isError":true,"content":[{"type":"text","text":"ASM tool is not available"}]})
                }
            }
        }
        _ => return Json(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
        )
        .into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
