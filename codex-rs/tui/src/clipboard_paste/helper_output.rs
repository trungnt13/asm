//! Capture bounded clipboard data and reap the helper if cancelled.

use super::PasteImageError;
use std::process::ExitStatus;
use std::process::Stdio;
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

#[tracing::instrument(skip_all)]
pub(crate) async fn read_command(
    command: tokio::process::Command,
    deadline: Instant,
    cancel: &CancellationToken,
    limit: u64,
) -> Result<Option<Vec<u8>>, PasteImageError> {
    let output = capture_command(command, deadline, cancel, limit).await?;
    Ok(output.status.success().then_some(output.stdout))
}

pub(crate) struct ClipboardOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

#[tracing::instrument(skip_all)]
pub(crate) async fn capture_command(
    mut command: tokio::process::Command,
    deadline: Instant,
    cancel: &CancellationToken,
    limit: u64,
) -> Result<ClipboardOutput, PasteImageError> {
    if Instant::now() >= deadline {
        return Err(PasteImageError::TimedOut);
    }
    if cancel.is_cancelled() {
        return Err(PasteImageError::Cancelled);
    }
    let mut child = command
        .process_group(/*pgroup*/ 0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(/*kill_on_drop*/ true)
        .spawn()?;
    let read = async {
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("missing clipboard pipe"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("missing clipboard error pipe"))?;
        let (stdout, stderr) = tokio::try_join!(
            async {
                let mut bytes = Vec::new();
                (&mut stdout).take(limit).read_to_end(&mut bytes).await?;
                if bytes.len() as u64 == limit && stdout.read(&mut [0]).await? > 0 {
                    return Err(PasteImageError::IoError(format!(
                        "clipboard data exceeds the {limit}-byte input limit"
                    )));
                }
                Ok(bytes)
            },
            async {
                let mut bytes = Vec::new();
                (&mut stderr).take(1024).read_to_end(&mut bytes).await?;
                tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
                Ok(bytes)
            },
        )?;
        let status = child.wait().await?;
        Ok(ClipboardOutput {
            status,
            stdout,
            stderr,
        })
    };
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(PasteImageError::Cancelled),
        () = tokio::time::sleep_until(deadline.into()) => Err(PasteImageError::TimedOut),
        result = read => result,
    };
    if result.is_err() {
        crate::command_output::stop_clipboard_helper(&mut child).await?;
    }
    result
}

#[cfg(test)]
#[path = "wsl_image_tests.rs"]
mod tests;
