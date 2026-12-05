use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

pub(super) fn personal_auth(profile: &Path) -> Result<()> {
    let admin = match std::env::consts::OS {
        "macos" => "/Library/Application Support/Antigravity/admin_settings.json",
        "linux" => "/etc/antigravity/admin_settings.json",
        _ => bail!("Antigravity supports Linux and macOS only"),
    };
    ensure!(
        !Path::new(admin).try_exists()?,
        "Antigravity enterprise settings are present"
    );
    let gemini = profile.join(".gemini");
    let cli = gemini.join("antigravity-cli");
    let token = cli.join("antigravity-oauth-token");
    let sign_in = || {
        format!(
            "Sign in to the private SEN AGY profile: run agy with HOME set to {}",
            profile.display()
        )
    };
    check_directory(profile, /*permission_mask*/ 0o077)?;
    ensure!(
        check_optional_profile_directory(&gemini)? && check_optional_profile_directory(&cli)?,
        "{}",
        sign_in()
    );
    let auth = read_profile_json(&token, /*permission_mask*/ 0o077)?;
    ensure!(
        auth["auth_method"] == "consumer"
            && auth["token"]["access_token"]
                .as_str()
                .is_some_and(|token| !token.is_empty()),
        "Antigravity requires a personal login. {}",
        sign_in()
    );
    let settings = read_profile_json(&cli.join("settings.json"), /*permission_mask*/ 0o022)?;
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
    profile_directory(&config)?;
    let legacy = gemini.join("antigravity");
    let legacy_mcp =
        check_optional_profile_directory(&legacy)?.then(|| legacy.join("mcp_config.json"));
    for path in [
        config.join("mcp_config.json"),
        cli.join("mcp_config.json"),
        gemini.join("mcp_config.json"),
    ]
    .into_iter()
    .chain(legacy_mcp)
    {
        let global_mcp = read_profile_json(&path, /*permission_mask*/ 0o022)?;
        ensure!(
            global_mcp.is_null()
                || global_mcp.as_object().is_some_and(|config| {
                    config.iter().all(|(key, value)| {
                        key == "mcpServers"
                            && value.as_object().is_some_and(serde_json::Map::is_empty)
                    })
                }),
            "Antigravity global MCP is configured in the SEN profile"
        );
    }
    ensure!(
        !config.join("hooks.json").try_exists()? && !cli.join("hooks.json").try_exists()?,
        "Antigravity global hooks are configured in the SEN profile"
    );
    Ok(())
}

fn read_profile_json(path: &Path, permission_mask: u32) -> Result<Value> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(error).context("opening the private Antigravity profile"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "The private Antigravity profile contains an invalid configuration file"
    );
    check_owner(&metadata, permission_mask)?;
    let mut content = String::new();
    file.read_to_string(&mut content)
        .context("reading the private Antigravity profile")?;
    if content.trim().is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_str(content.trim_start_matches('\u{feff}'))
            .context("invalid JSON in the private Antigravity profile")
    }
}

pub(super) fn private_directory(path: &Path) -> Result<()> {
    create_directory(path)?;
    check_directory(path, /*permission_mask*/ 0o077)
}

pub(super) fn profile_directory(path: &Path) -> Result<()> {
    create_directory(path)?;
    // Native sign-in creates configuration subdirectories below the owner-only HOME.
    check_directory(path, /*permission_mask*/ 0o022)
}

fn create_directory(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(/*mode*/ 0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).context("creating a private Antigravity directory"),
    }
}

pub(super) fn check_directory(path: &Path, permission_mask: u32) -> Result<()> {
    let metadata =
        fs::symlink_metadata(path).context("checking a private Antigravity directory")?;
    ensure!(
        metadata.is_dir(),
        "Antigravity expected a private directory"
    );
    check_owner(&metadata, permission_mask)
}

fn check_optional_profile_directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "Antigravity expected a private directory"
            );
            check_owner(&metadata, /*permission_mask*/ 0o022)?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("checking a private Antigravity directory"),
    }
}

fn check_owner(metadata: &fs::Metadata, permission_mask: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments or failure case.
        let owner = unsafe { libc::geteuid() };
        ensure!(
            metadata.uid() == owner && metadata.mode() & permission_mask == 0,
            "Antigravity profile or workspace permissions are not private"
        );
    }
    #[cfg(not(unix))]
    let _ = (metadata, permission_mask);
    Ok(())
}

pub(super) struct PrivateFile(PathBuf);

impl PrivateFile {
    pub(super) fn install(path: PathBuf, content: &[u8]) -> Result<Self> {
        let parent = path
            .parent()
            .context("missing Antigravity configuration directory")?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(content)?;
        // Replace a stale bridge config without following a symlink.
        file.persist(&path).map_err(|error| error.error)?;
        Ok(Self(path))
    }
}

impl Drop for PrivateFile {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(%error, "could not remove private Antigravity configuration");
        }
    }
}
