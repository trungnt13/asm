#[path = "agy_profile.rs"]
mod profile;

use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::Prompt;
use crate::frames::FramePolicy;
use crate::process::ExternalProcess;
use crate::process::StderrPolicy;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use profile::PrivateFile;
use profile::check_directory;
use profile::check_optional_profile_directory;
use profile::private_directory;
use profile::profile_directory;
use profile::project_native_login;
use serde_json::Value;
use serde_json::json;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct AgyOptions {
    pub workspace: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub conversation_id: Option<String>,
    pub system_instructions: String,
    pub mcp_server: Value,
}

pub struct AgyRuntime {
    profile: PathBuf,
    workspace: PathBuf,
    model: String,
    effort: String,
    conversation_id: String,
    agent_name: String,
    prepared: Option<PreparedTurn>,
    agent: Option<PrivateFile>,
    mcp_server: Value,
    unavailable: bool,
}

struct PreparedTurn {
    process: ExternalProcess,
    _mcp_config: PrivateFile,
    id: String,
}

pub struct AgyRunFailed(Value);

impl AgyRunFailed {
    pub fn result(&self) -> &Value {
        &self.0
    }
}

impl std::fmt::Display for AgyRunFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Antigravity reported a print turn error")
    }
}

impl std::fmt::Debug for AgyRunFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgyRunFailed")
            .finish_non_exhaustive()
    }
}

impl std::error::Error for AgyRunFailed {}

impl AgyRuntime {
    pub fn clear_stale_login(workspace: &Path) -> Result<()> {
        let mut path = workspace.to_path_buf();
        if !check_optional_profile_directory(&path)? {
            return Ok(());
        }
        for directory in [".sen-home", ".gemini", "antigravity-cli"] {
            path.push(directory);
            if !check_optional_profile_directory(&path)? {
                return Ok(());
            }
        }
        PrivateFile::remove_at(&path.join("antigravity-oauth-token"))
            .context("removing a stale Antigravity access token")
    }

    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: AgyOptions) -> Result<Self> {
        ensure!(
            matches!(
                options.model.as_str(),
                "gemini-4-hydrogen" | "gemini-4-neon"
            ),
            "Unknown AGY model"
        );
        let effort = options.effort.unwrap_or_else(|| "medium".to_owned());
        ensure!(
            matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max"),
            "Unsupported AGY reasoning effort"
        );
        let conversation_id = match options.conversation_id {
            Some(id) => {
                Uuid::parse_str(&id).context("Invalid Antigravity print conversation ID")?;
                id
            }
            None => String::new(),
        };
        ensure!(
            options.workspace.is_absolute(),
            "Antigravity requires an absolute workspace path"
        );
        private_directory(&options.workspace)?;
        let workspace = options.workspace.canonicalize()?;
        let profile = workspace.join(".sen-home");
        private_directory(&profile)?;
        let gemini = profile.join(".gemini");
        let config = gemini.join("config");
        let agents = config.join("agents");
        profile_directory(&gemini)?;
        profile_directory(&config)?;
        profile_directory(&agents)?;
        private_directory(&workspace.join(".git"))?;
        // AGY discovers MCP at the Git root. Stop discovery at SEN's empty workspace.
        ensure!(
            isolated_command("git", &profile, &workspace)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["init", "--quiet", "--template="])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(/*kill_on_drop*/ true)
                .status()
                .await
                .context("initializing the private Antigravity workspace (requires git)")?
                .success(),
            "Could not initialize the private Antigravity workspace"
        );
        private_directory(&workspace.join(".agents"))?;

        let agent_id = workspace
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| Uuid::parse_str(stem).ok())
            .unwrap_or_else(Uuid::new_v4);
        let agent_name = format!("sen-code-mode-{agent_id}");
        let definition = format!(
            "---\nname: {agent_name}\ndescription: SEN Code Mode\nmainAgent: true\nsubagent: false\ninheritCustomizations: false\ninheritMcp: true\nexcludeDefaultComponents: true\ntools: []\n---\nUse the SEN tools and workflow.\n\n{}\n",
            options.system_instructions
        );
        let agent = PrivateFile::install(
            agents.join(format!("{agent_name}.md")),
            definition.as_bytes(),
        )
        .context("writing the private Antigravity agent")?;
        Ok(Self {
            profile,
            workspace,
            model: options.model,
            effort,
            conversation_id,
            agent_name,
            agent: Some(agent),
            mcp_server: options.mcp_server,
            prepared: None,
            unavailable: false,
        })
    }

    pub fn has_exited(&mut self) -> Result<bool> {
        Ok(self.unavailable)
    }

    pub fn validate_prompt(prompt: &Prompt) -> Result<()> {
        prompt_frame(prompt).map(drop)
    }

    pub fn session_id(&self) -> &str {
        &self.conversation_id
    }

    #[tracing::instrument(skip_all)]
    pub async fn prepare_turn(&mut self, cancel: CancellationToken) -> Result<()> {
        ensure!(
            !self.unavailable,
            "Antigravity conversation is not available"
        );
        ensure!(!cancel.is_cancelled(), "Antigravity turn was not submitted");
        ensure!(
            self.prepared.is_none(),
            "Antigravity already prepared a print turn"
        );

        check_directory(&self.workspace, /*permission_mask*/ 0o077)?;
        check_directory(
            &self.workspace.join(".agents"),
            /*permission_mask*/ 0o077,
        )?;
        check_directory(&self.workspace.join(".git"), /*permission_mask*/ 0o077)?;
        for relative in [".agents/hooks.json", ".agents/plugins", ".gemini"] {
            match std::fs::symlink_metadata(self.workspace.join(relative)) {
                Ok(_) => bail!("Antigravity workspace contains {relative}"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).context("checking the private Antigravity workspace");
                }
            }
        }
        let workspace = self
            .workspace
            .to_str()
            .context("Antigravity requires a UTF-8 workspace path")?;
        let settings = json!({"useG1Credits": false, "trustedWorkspaces": [workspace]});
        let mut command = isolated_command("agy", &self.profile, &self.workspace);
        command
            .args([
                "--agent",
                &self.agent_name,
                "--model",
                &self.model,
                "--effort",
                &self.effort,
            ])
            .args([
                "--dangerously-skip-permissions",
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "-p=",
                "--settings",
            ])
            .arg(settings.to_string());
        if !self.conversation_id.is_empty() {
            command.args(["--conversation", &self.conversation_id]);
        }
        // Keep the bridge bearer out of the agent definition and native trajectory.
        let mcp_config = PrivateFile::install(
            self.workspace.join(".agents/mcp_config.json"),
            &serde_json::to_vec(&self.mcp_server)?,
        )
        .context("writing the private Antigravity MCP configuration")?;
        let login = project_native_login(&self.profile)?;
        command.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
        let mut process =
            ExternalProcess::spawn(command, FramePolicy::AgyPrint, StderrPolicy::Discard)
                .context("starting Antigravity print mode (requires agy on PATH)")?;
        let id = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity turn was not submitted")),
            id = self.confirm_init(&mut process) => id,
        };
        let id = match id {
            Ok(id) => id,
            Err(error) => {
                process.kill().await;
                return Err(error);
            }
        };
        // The authenticated process no longer needs the staged file.
        if let Err(error) = login.remove() {
            process.kill().await;
            return Err(error).context("removing the temporary Antigravity access token");
        }
        self.prepared = Some(PreparedTurn {
            process,
            _mcp_config: mcp_config,
            id,
        });
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
    ) -> Result<ExternalTurnOutcome> {
        let mut prepared = self
            .prepared
            .take()
            .context("Antigravity print turn was not prepared")?;
        ensure!(!cancel.is_cancelled(), "Antigravity turn was not submitted");
        let frame = prompt_frame(prompt)?;
        // Once stdin may have been submitted, only a clean result can reopen the conversation.
        self.unavailable = true;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity turn interrupted")),
            result = read_turn(&mut prepared.process, &prepared.id, frame, &events) => result,
        };
        let cleanup = prepared.process.terminate().await;
        let result = result?;
        cleanup.context("cleaning up Antigravity print mode")?;
        self.conversation_id = std::mem::take(&mut prepared.id);
        self.unavailable = false;
        Ok(ExternalTurnOutcome {
            result: Some(result),
            interrupted: false,
            submitted_steering_count: 0,
            failure: None,
        })
    }

    #[tracing::instrument(skip_all)]
    pub async fn shutdown(&mut self) -> Result<()> {
        self.unavailable = true;
        let result = if let Some(mut prepared) = self.prepared.take() {
            prepared.process.terminate().await
        } else {
            Ok(())
        };
        self.agent.take();
        result
    }

    #[tracing::instrument(skip_all)]
    async fn confirm_init(&mut self, process: &mut ExternalProcess) -> Result<String> {
        let start = timeout(Duration::from_secs(/*secs*/ 60), process.frames.recv())
            .await
            .context("Antigravity print setup timed out")?
            .context("Antigravity reader stopped before init")??;
        if start["event"] == "result"
            && start["result"]["error"] == "authentication failed or timed out"
        {
            bail!(
                "Antigravity could not use your saved access token; open native agy to renew the login, then retry"
            );
        }
        ensure!(
            start["event"] == "init",
            "Antigravity print mode did not initialize"
        );
        let id = start["conversation_id"]
            .as_str()
            .context("Antigravity print init omitted its conversation ID")?;
        Uuid::parse_str(id).context("Invalid Antigravity print conversation ID")?;
        ensure!(
            self.conversation_id.is_empty() || self.conversation_id == id,
            "Wrong Antigravity print conversation ID"
        );
        let init = &start["init"];
        ensure!(
            init["permission_mode"] == "always-proceed"
                && init["model"] == self.model
                && init["agent"] == self.agent_name
                && init["cwd"]
                    .as_str()
                    .is_some_and(|cwd| Path::new(cwd) == self.workspace),
            "Antigravity did not confirm the requested model, agent, permissions, and workspace"
        );
        Ok(id.to_owned())
    }
}

#[tracing::instrument(skip_all)]
async fn read_turn(
    process: &mut ExternalProcess,
    id: &str,
    prompt: Value,
    events: &mpsc::Sender<Value>,
) -> Result<Value> {
    process.write_frame(prompt).await?;
    process.close_stdin();
    let mut streamed = String::new();
    let mut previous_step = None;
    loop {
        let mut frame = process
            .frames
            .recv()
            .await
            .context("Antigravity reader stopped")??;
        match frame["event"].as_str() {
            Some("step_update") if frame["step_update"]["step_type"] == "agent_response" => {
                let step = &frame["step_update"];
                if let Some(text) = step["text_delta"].as_str().filter(|text| !text.is_empty()) {
                    ensure!(
                        step["conversation_id"] == id,
                        "Wrong Antigravity print update conversation ID"
                    );
                    let index = step["step_index"]
                        .as_u64()
                        .context("Antigravity print update omitted its step index")?;
                    if previous_step.is_some_and(|previous| previous != index) {
                        events
                            .send(json!({"type": "assistant_end"}))
                            .await
                            .context("Antigravity consumer closed")?;
                        streamed.clear();
                    }
                    previous_step = Some(index);
                    streamed.push_str(text);
                    events
                        .send(json!({"type": "assistant_delta", "text": text}))
                        .await
                        .context("Antigravity consumer closed")?;
                }
            }
            Some("result") => {
                let result = frame["result"].take();
                ensure!(
                    result["conversation_id"] == id,
                    "Wrong Antigravity print result conversation ID"
                );
                if result["status"] == "ERROR" {
                    return Err(AgyRunFailed(result).into());
                }
                let status = process
                    .wait_for_exit()
                    .await
                    .context("Antigravity print process did not exit after its result")?;
                // num_turns counts the conversation; this process sent only one user frame.
                ensure!(
                    result["status"] == "SUCCESS",
                    "Antigravity did not complete the print turn"
                );
                ensure!(
                    status.success(),
                    "Antigravity print process exited with {status}"
                );
                let response = result["response"]
                    .as_str()
                    .context("Antigravity print result omitted its response")?;
                let remaining = match response.strip_prefix(&streamed) {
                    Some(remaining) => remaining,
                    None => {
                        events
                            .send(json!({"type": "assistant_end"}))
                            .await
                            .context("Antigravity consumer closed")?;
                        response
                    }
                };
                if !remaining.is_empty() {
                    events
                        .send(json!({"type": "assistant_delta", "text": remaining}))
                        .await
                        .context("Antigravity consumer closed")?;
                }
                return Ok(result);
            }
            Some("init") => bail!("Duplicate Antigravity print init"),
            Some(_) => {}
            None => bail!("Invalid Antigravity print frame"),
        }
    }
}

fn prompt_frame(prompt: &Prompt) -> Result<Value> {
    let text = match prompt {
        Prompt::Text(text) => text.clone(),
        Prompt::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                InputBlock::Text { text } => Ok(text.as_str()),
                InputBlock::Image { .. } => {
                    bail!("Antigravity print mode does not support image inputs in SEN")
                }
            })
            .collect::<Result<Vec<_>>>()?
            .join("\n\n"),
    };
    let text = if text.trim_start().starts_with('/') {
        format!("User message:\n{text}")
    } else {
        text
    };
    let frame = json!({"event": "user", "message": {"content": text}});
    ensure!(
        serde_json::to_vec(&frame)?.len() < FramePolicy::AgyPrint.input_limit(&frame),
        "Antigravity print input exceeds its frame limit"
    );
    Ok(frame)
}

fn isolated_command(program: &str, profile: &Path, workspace: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir(workspace)
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("HOME", profile)
        .env("XDG_CONFIG_HOME", profile.join(".config"))
        .env("XDG_CACHE_HOME", profile.join(".cache"))
        .env("XDG_DATA_HOME", profile.join(".local/share"))
        .env("XDG_STATE_HOME", profile.join(".local/state"))
        .env("TMPDIR", workspace);
    command
}
