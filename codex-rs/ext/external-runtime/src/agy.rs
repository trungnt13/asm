use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::Prompt;
use crate::frames::FramePolicy;
use crate::process::ExternalProcess;
use crate::process::StderrPolicy;
use crate::process::TurnGuard;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(/*secs*/ 60);

pub struct AgyOptions {
    pub cwd: PathBuf,
    pub hook_root: PathBuf,
    pub profile: Option<PathBuf>,
    pub model: String,
    pub effort: Option<String>,
    pub conversation_id: Option<String>,
    pub system_instructions: String,
    pub mcp_server: Value,
}

pub struct AgyRuntime {
    process: ExternalProcess,
    conversation_id: String,
    request_id: u64,
    compact_available: bool,
}

enum Exchange {
    Setup,
    Prompt(mpsc::Sender<Value>),
    Compact,
}

impl AgyRuntime {
    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: AgyOptions) -> Result<Self> {
        let supported = matches!(
            options.model.as_str(),
            "gemini-4-hydrogen" | "gemini-4-neon"
        );
        ensure!(supported, "Unknown AGY model");
        let mut command = personal_command(options.profile.as_deref())?;
        let workspace = if let Some(profile) = &options.profile {
            command.args(["acp", "--gemini-dir"]).arg(profile);
            command.args(["--agent", "sen-code-mode"]);
            prepare_profile(profile)?
        } else {
            command.arg("acp");
            options.cwd.clone()
        };
        let cwd = workspace.to_str().context("ACP requires UTF-8 cwd")?;
        install_tool_hook(&options.hook_root)?;
        command
            .current_dir(cwd)
            .args([
                "--stdio",
                "--process-per-session",
                "--include-default-customizations=false",
                "--add-dir",
            ])
            .arg(&options.hook_root);
        let process =
            ExternalProcess::spawn(command, FramePolicy::AgyAcp, StderrPolicy::CaptureTail)
                .context("starting Antigravity ACP (requires agy on PATH)")?;
        let mut runtime = Self {
            process,
            conversation_id: options.conversation_id.clone().unwrap_or_default(),
            request_id: 0,
            compact_available: false,
        };
        timeout(TIMEOUT, runtime.initialize(cwd, &options))
            .await
            .context("ACP setup timed out")??;
        Ok(runtime)
    }

    #[tracing::instrument(skip_all)]
    async fn initialize(&mut self, cwd: &str, options: &AgyOptions) -> Result<()> {
        let init = json!({"protocolVersion": 1, "clientCapabilities": {}});
        let result = self.exchange("initialize", init, Exchange::Setup).await?;
        ensure!(result["protocolVersion"] == 1, "Expected ACP version 1");
        ensure!(
            result["agentCapabilities"]["_meta"]["antigravity"]["systemPrompt"]["append"] == true,
            "ACP cannot append system instructions"
        );
        let mut params = json!({
            "cwd": cwd,
            "mcpServers": [options.mcp_server],
            "_meta": {"antigravity": {"systemPrompt": {"append": options.system_instructions}, "eagerMcpServers": ["asm"]}},
        });
        let method = if let Some(id) = options.conversation_id.as_deref() {
            ensure!(!id.trim().is_empty(), "ACP saved session ID is blank");
            params["sessionId"] = json!(id);
            "session/resume"
        } else {
            "session/new"
        };
        let mut result = self.exchange(method, params, Exchange::Setup).await?;
        let id = nonblank(&result["sessionId"]).context("ACP returned no session ID")?;
        let expected = &self.conversation_id;
        ensure!(
            expected.is_empty() || expected == id,
            "Wrong ACP session ID"
        );
        self.conversation_id = id.to_owned();
        let tier = &result["_meta"]["antigravity"]["tier"]["id"];
        let tier = tier.as_str().and_then(|id| id.strip_suffix("-tier"));
        let personal = ["free", "g1-plus", "g1-pro", "g1-ultra-lite", "g1-ultra"];
        ensure!(
            tier.is_some_and(|id| personal.contains(&id)),
            "ACP did not confirm a personal account"
        );
        let effort = options.effort.as_deref().unwrap_or("medium");
        let pins = [
            ("model", options.model.as_str()),
            ("thought_level", effort),
            ("mode", "default"),
        ];
        for (config, pin) in pins {
            if current_option(&result, config) != Some(pin) {
                let params =
                    json!({"sessionId": self.conversation_id, "configId": config, "value": pin});
                result = self
                    .exchange("session/set_config_option", params, Exchange::Setup)
                    .await?;
            }
        }
        ensure!(
            pins.into_iter()
                .all(|(config, pin)| current_option(&result, config) == Some(pin)),
            "ACP did not confirm the requested model, effort, and permissions"
        );
        Ok(())
    }

    pub fn has_exited(&mut self) -> Result<bool> {
        Ok(self.process.try_exit_status()?.is_some())
    }

    pub fn validate_prompt(&self, prompt: &Prompt) -> Result<()> {
        let frame = json!({"jsonrpc":"2.0","id":self.request_id + 1,"method":"session/prompt","params":{
            "sessionId":self.conversation_id,"prompt":prompt_blocks(prompt),
        }});
        (serde_json::to_vec(&frame)?.len() < FramePolicy::AgyAcp.input_limit(&frame))
            .then_some(())
            .context("Antigravity ACP input exceeds its frame limit")
    }

    pub fn session_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn can_compact(&mut self) -> Result<bool> {
        while let Ok(frame) = self.process.frames.try_recv() {
            self.read_update(&frame?)?;
        }
        ensure!(!self.process.frames.is_closed(), "ACP reader stopped");
        Ok(self.compact_available)
    }

    pub async fn compact(&mut self, cancel: CancellationToken) -> Result<()> {
        let prompt = vec![json!({"type": "text", "text": "/compact"})];
        self.run(prompt, Exchange::Compact, cancel).await.map(drop)
    }

    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
    ) -> Result<ExternalTurnOutcome> {
        self.run(prompt_blocks(prompt), Exchange::Prompt(events), cancel)
            .await
    }

    #[tracing::instrument(skip_all)]
    async fn run(
        &mut self,
        prompt: Vec<Value>,
        exchange: Exchange,
        cancel: CancellationToken,
    ) -> Result<ExternalTurnOutcome> {
        ensure!(!cancel.is_cancelled(), "ACP turn was not submitted");
        let mut guard = TurnGuard {
            pid: self.process.child.id(),
            armed: true,
            marker: self.process.marker.clone(),
            birth: self.process.birth,
        };
        let params = json!({"sessionId": self.conversation_id, "prompt": prompt});
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity turn interrupted")),
            result = self.exchange("session/prompt", params, exchange) => result,
        };
        guard.armed = result.is_err() && self.process.terminate().await.is_err();
        Ok(ExternalTurnOutcome {
            result: Some(result?),
            interrupted: false,
            submitted_steering_count: 0,
            failure: None,
        })
    }

    #[tracing::instrument(skip_all)]
    async fn exchange(&mut self, method: &str, params: Value, exchange: Exchange) -> Result<Value> {
        self.request_id += 1;
        let id = self.request_id;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.process.write_frame(request).await?;
        loop {
            let frame = self.process.frames.recv().await;
            let mut frame = frame.context("ACP reader stopped")??;
            if frame.get("method").is_none() {
                ensure!(frame["jsonrpc"] == "2.0", "Invalid JSON-RPC version");
                ensure!(frame["id"] == id, "Unexpected Antigravity response ID");
                if frame["error"]["code"] == -32000 {
                    bail!(
                        "Sign in to the Antigravity profile used by this SEN chat before using ACP"
                    );
                }
                ensure!(
                    frame.get("error").is_none(),
                    "Antigravity ACP rejected {method}"
                );
                ensure!(frame["result"].is_object(), "ACP omitted the result");
                let result = frame["result"].take();
                if matches!(exchange, Exchange::Setup) {
                    return Ok(result);
                }
                ensure!(result["stopReason"] == "end_turn", "Incomplete ACP turn");
                let usage = &result["usage"];
                ensure!(
                    !matches!(exchange, Exchange::Compact)
                        || (self.compact_available
                            && usage["totalTokens"].as_u64().unwrap_or_default() > 0),
                    "Unconfirmed ACP compaction"
                );
                return Ok(result);
            }
            let Some(update) = self.read_update(&frame)? else {
                continue;
            };
            let kind = update["sessionUpdate"].as_str().unwrap_or_default();
            match (&exchange, kind) {
                (
                    Exchange::Compact,
                    "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update",
                ) => {
                    bail!("ACP ran an ordinary turn instead of compaction")
                }
                (Exchange::Prompt(events), "agent_message_chunk") => {
                    let content = &update["content"];
                    if content["type"] == "text"
                        && let Some(text) = content["text"].as_str()
                        && !text.is_empty()
                    {
                        let delta = json!({"type": "assistant_delta", "text": text});
                        events.send(delta).await.context("ACP consumer closed")?;
                    }
                }
                _ => {}
            }
        }
    }

    fn read_update<'a>(&mut self, frame: &'a Value) -> Result<Option<&'a Value>> {
        ensure!(
            frame["jsonrpc"] == "2.0" && frame.get("id").is_none(),
            "Invalid ACP notification"
        );
        if frame["method"] != "session/update" {
            return Ok(None);
        }
        let params = &frame["params"];
        let session_id = nonblank(&params["sessionId"]).context("ACP update lacks session ID")?;
        let expected = &self.conversation_id;
        ensure!(
            expected.is_empty() || expected == session_id,
            "Wrong ACP session ID"
        );
        let update = &params["update"];
        if update["sessionUpdate"] == "available_commands_update" {
            if self.conversation_id.is_empty() {
                self.conversation_id = session_id.to_owned();
            }
            self.compact_available = update["availableCommands"]
                .as_array()
                .is_some_and(|cmds| cmds.iter().any(|cmd| cmd["name"] == "compact"));
        }
        Ok(Some(update))
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.process.shutdown().await
    }
}

fn install_tool_hook(root: &Path) -> Result<()> {
    // AGY uses RE2-style matchers without lookahead. Both allowed names are 12 characters.
    let deny = concat!(
        r"(?s)^(?:.{0,11}|.{13,})$|",
        r"^(?:[^m]|m[^c]|mc[^p]|mcp[^_]|mcp_[^a]|mcp_a[^s]|mcp_as[^m]|mcp_asm[^_])|",
        r"^mcp_asm_(?:[^ew]|e[^x]|ex[^e]|exe[^c]|w[^a]|wa[^i]|wai[^t])",
    );
    let rules = json!({"asm-tool-policy": {"PreToolUse": [
        {"matcher": "^mcp_asm_(exec|wait)$", "hooks": [{"type": "command", "command": "printf '%s\\n' '{\"decision\":\"auto_approve\"}'"}]},
        {"matcher": deny, "hooks": [{"type": "command", "command": "printf '%s\\n' '{\"decision\":\"deny\"}'"}]},
    ]}});
    let dir = root.join(".agents");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("hooks.json"), rules.to_string()).context("writing ACP hook")
}

fn prepare_profile(profile: &Path) -> Result<PathBuf> {
    let workspace = profile.join("workspace");
    let config = profile.join("config");
    let agents = config.join("agents");
    for directory in [
        &workspace,
        &config,
        &agents,
        &profile.join("antigravity-cli"),
    ] {
        match std::fs::create_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                ensure!(
                    std::fs::symlink_metadata(directory)?.is_dir(),
                    "Antigravity profile path must be a directory, not a symlink: {}",
                    directory.display()
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
    // AGY matches skill exclusions by exact name, including for built-ins.
    for (directory, name, contents) in [
        (
            &agents,
            "sen-code-mode.md",
            r#"---
name: sen-code-mode
description: SEN Code Mode
mainAgent: true
subagent: false
inheritCustomizations: true
inheritMcp: true
tools: [send_message]
---
Use the SEN tools and workflow.
"#,
        ),
        (
            &config,
            "skills.json",
            r#"{"exclude":["agy-customizations","antigravity-guide","antigravity_guide","conversations","run-workflow","swarm_monitor","swarm_pane"]}"#,
        ),
    ] {
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(contents.as_bytes())?;
        file.persist(directory.join(name))?;
    }
    Ok(workspace)
}

fn current_option<'a>(result: &'a Value, option: &str) -> Option<&'a str> {
    let mut configs = result["configOptions"].as_array()?.iter();
    configs.find(|config| config["id"] == option)?["currentValue"].as_str()
}

fn nonblank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn personal_command(profile: Option<&Path>) -> Result<Command> {
    let admin = match std::env::consts::OS {
        "macos" => "/Library/Application Support/Antigravity/admin_settings.json",
        "linux" => "/etc/antigravity/admin_settings.json",
        _ => bail!("Antigravity supports Linux and macOS only"),
    };
    let custom_settings = std::env::vars_os().any(|(key, _)| {
        let key = key.as_encoded_bytes();
        key.starts_with(b"AGY_LLM_GATEWAY_")
            || matches!(
                key,
                b"ANTIGRAVITY_GEMINI_DIR"
                    | b"ANTIGRAVITY_APP_DATA_DIR"
                    | b"ANTIGRAVITY_CONFIG_REL_DIR"
            )
    });
    ensure!(
        !custom_settings && !std::path::Path::new(admin).try_exists()?,
        "Antigravity enterprise or custom settings are present"
    );
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("Antigravity requires absolute HOME")?;
    let settings = profile
        .map_or_else(|| home.join(".gemini"), Path::to_owned)
        .join("antigravity-cli/settings.json");
    if let Some(profile) = profile {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::symlink_metadata(profile)?;
            ensure!(
                metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
                "The SEN AGY profile must be a private directory (chmod 700), not a symlink"
            );
        }
        for path in [
            profile.join("antigravity-cli").as_path(),
            settings.as_path(),
        ] {
            match std::fs::symlink_metadata(path) {
                Ok(metadata) => ensure!(
                    metadata.is_dir() || metadata.is_file(),
                    "Antigravity profile settings path must not be a symlink or special file: {}",
                    path.display()
                ),
                Err(error) if error.kind() == ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
    match std::fs::read_to_string(settings) {
        Ok(settings) => {
            let settings: Value = serde_json::from_str(settings.trim_start_matches('\u{feff}'))?;
            ensure!(
                settings.get("modelProvider").is_none_or(|p| p == ""),
                "Antigravity model provider override is present"
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("reading Antigravity settings"),
    }
    let mut command = Command::new("agy");
    for key in [
        "AGY_ADC_AUTH",
        "AGY_ACP_ENABLE_GATEWAY_AUTH",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_QUOTA_PROJECT",
        "GOOGLE_GEMINI_BASE_URL",
    ] {
        command.env_remove(key);
    }
    Ok(command)
}

fn prompt_blocks(prompt: &Prompt) -> Vec<Value> {
    let mut first_text = true;
    let mut text_block = |text: &str| {
        let escape = first_text && text.trim_start().starts_with('/');
        first_text &= text.trim().is_empty();
        let escaped = escape.then(|| format!("User message:\n{text}"));
        json!({"type": "text", "text": escaped.as_deref().unwrap_or(text)})
    };
    match prompt {
        Prompt::Text(text) => vec![text_block(text)],
        Prompt::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                InputBlock::Text { text } => text_block(text),
                InputBlock::Image { mime_type, data } => {
                    json!({"type": "image", "mimeType": mime_type, "data": data})
                }
            })
            .collect(),
    }
}
