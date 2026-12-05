use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;

pub(super) const HOME_DIR: &str = ".sen-home";
const TOKEN_NAME: &str = "antigravity-oauth-token";
const CLI_DIRS: [&str; 2] = [".gemini", "antigravity-cli"];

pub(super) const LOGIN_DIRS: [(&str, u32); 3] = [
    (HOME_DIR, 0o077),
    (".sen-home/.gemini", 0o022),
    (".sen-home/.gemini/antigravity-cli", 0o022),
];

pub(super) fn clear_stale_login(workspace: &Path) -> Result<()> {
    if !directory_exists(workspace, /*mask*/ 0o077)? {
        return Ok(());
    }
    let mut cli = workspace.to_path_buf();
    for (relative, mask) in LOGIN_DIRS {
        cli = workspace.join(relative);
        if !directory_exists(&cli, mask)? {
            return Ok(());
        }
    }
    remove_file(&cli.join(TOKEN_NAME)).context("removing a stale Antigravity access token")
}

pub(super) fn project_native_login(home: &Path) -> Result<PrivateFile> {
    let admin = match std::env::consts::OS {
        "macos" => "/Library/Application Support/Antigravity/admin_settings.json",
        "linux" => "/etc/antigravity/admin_settings.json",
        _ => bail!("Antigravity supports Linux and macOS only"),
    };
    ensure!(
        !Path::new(admin).try_exists()?
            && !std::env::vars_os().any(|(key, _)| {
                let key = key.as_encoded_bytes();
                key.starts_with(b"AGY_LLM_GATEWAY_")
                    || matches!(
                        key,
                        b"ANTIGRAVITY_GEMINI_DIR"
                            | b"ANTIGRAVITY_APP_DATA_DIR"
                            | b"ANTIGRAVITY_CONFIG_REL_DIR"
                    )
            }),
        "Antigravity enterprise or custom login settings are present"
    );
    let mut native = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .context("Antigravity requires the native login HOME on the SEN host")?;
    let sign_in = "Open native agy on the SEN host and sign in to your personal Google account.";
    for part in CLI_DIRS {
        native.push(part);
        ensure!(directory_exists(&native, /*mask*/ 0o022)?, "{sign_in}");
    }
    let auth = read_json(&native.join(TOKEN_NAME), /*mask*/ 0o077)?;
    let token = &auth["token"];
    ensure!(
        auth["auth_method"] == "consumer"
            && token["access_token"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        "Antigravity requires a file-backed personal login. {sign_in}"
    );
    // Only project scalar startup fields; never pass through the native token object.
    let mut login =
        json!({"auth_method": "consumer", "token": {"access_token": token["access_token"]}});
    if let Some(email) = auth["id_token_email"].as_str() {
        login["id_token_email"] = json!(email);
    }
    for key in ["expiry", "token_type", "expires_in"] {
        let value = &token[key];
        if value.is_string() || value.is_number() {
            login["token"][key] = value.clone();
        }
    }
    let gemini = home.join(CLI_DIRS[0]);
    let cli = gemini.join(CLI_DIRS[1]);
    let settings = read_json(&cli.join("settings.json"), /*mask*/ 0o022)?;
    ensure!(
        settings
            .get("modelProvider")
            .is_none_or(|value| value == "")
            && settings
                .get("useG1Credits")
                .is_none_or(|value| value == false),
        "Antigravity model provider or Google One credit override is present in the SEN profile"
    );
    let config = gemini.join("config");
    let legacy = gemini.join("antigravity");
    for dir in [&gemini, &cli, &config, &legacy] {
        if directory_exists(dir, /*mask*/ 0o022)? {
            let mcp = read_json(&dir.join("mcp_config.json"), /*mask*/ 0o022)?;
            ensure!(
                mcp.is_null() || mcp == json!({}) || mcp == json!({"mcpServers": {}}),
                "Antigravity global MCP is configured in the SEN profile"
            );
            if dir == &cli || dir == &config {
                require_absent(&dir.join("hooks.json"))?;
            }
        }
    }
    // Publish only at the fixed recovery path, before the child starts.
    PrivateFile::create(cli.join(TOKEN_NAME), &serde_json::to_vec(&login)?)
        .context("staging the Antigravity access token")
}

fn read_json(path: &Path, mask: u32) -> Result<Value> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(error).context("opening the Antigravity profile"),
    };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Invalid Antigravity configuration file");
    check_owner(&metadata, mask)?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let content = content.trim_start_matches('\u{feff}').trim();
    if content.is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_str(content).context("invalid JSON in the Antigravity profile")
    }
}

pub(super) fn require_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => bail!("Antigravity isolation disallows {}", path.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("checking the private Antigravity profile"),
    }
}

pub(super) fn create_directory(path: &Path, mask: u32) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(/*mode*/ 0o700);
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            ensure!(
                directory_exists(path, mask)?,
                "Antigravity directory no longer exists"
            );
            Ok(())
        }
        Err(error) => Err(error).context("creating a private Antigravity directory"),
    }
}

pub(super) fn directory_exists(path: &Path, mask: u32) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("checking a private Antigravity directory"),
    };
    ensure!(
        metadata.is_dir(),
        "Antigravity expected a private directory"
    );
    check_owner(&metadata, mask)?;
    Ok(true)
}

fn check_owner(metadata: &fs::Metadata, mask: u32) -> Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no arguments or failure case.
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & mask == 0,
            "Antigravity profile or workspace permissions are not private"
        );
    }
    #[cfg(not(unix))]
    let _ = (metadata, mask);
    Ok(())
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) struct PrivateFile(PathBuf);

impl PrivateFile {
    pub(super) fn replace(path: PathBuf, content: &[u8]) -> Result<Self> {
        remove_file(&path)?;
        Self::create(path, content)
    }

    fn create(path: PathBuf, content: &[u8]) -> Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(/*mode*/ 0o600);
        let mut file = options.open(&path)?;
        let owned = Self(path);
        file.write_all(content)?;
        Ok(owned)
    }

    pub(super) fn remove(&self) -> std::io::Result<()> {
        remove_file(&self.0)
    }
}

impl Drop for PrivateFile {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            tracing::warn!(%error, "could not remove private Antigravity configuration");
        }
    }
}
