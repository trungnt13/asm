//! Run optional desktop preference probes without linking a Linux D-Bus client.

use std::process::Stdio;
use tokio::io::AsyncReadExt;

#[tracing::instrument(skip_all)]
pub(crate) async fn call(
    service: &str,
    object: &str,
    method: &str,
    args: &[&str],
) -> Option<String> {
    let executable = codex_utils_path::linux_system_executable("gdbus")?;
    let mut child = tokio::process::Command::new(executable)
        .args([
            "call",
            "--session",
            "--dest",
            service,
            "--object-path",
            object,
            "--method",
            method,
        ])
        .args(args)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(/*kill_on_drop*/ true)
        .spawn()
        .ok()?;
    // Both callers impose an overall deadline; dropping this future kills the probe.
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(1024)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() == 1024 || !child.wait().await.ok()?.success() {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(text.trim_end().to_owned())
}
