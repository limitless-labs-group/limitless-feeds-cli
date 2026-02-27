use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::Cli;
use crate::constants::{DEFAULT_CONFIG_DIR_NAME, DEFAULT_CONFIG_FILE_NAME};
use crate::models::ChainlinkSecrets;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChainlinkDsConfig {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FileConfig {
    #[serde(default)]
    pub api_url: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub chainlink_ds: ChainlinkDsConfig,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub api_url: String,
    pub timeout: u64,
    pub api_key: Option<String>,
    pub config_path: PathBuf,
    pub chainlink_secrets: Option<ChainlinkSecrets>,
}

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(DEFAULT_CONFIG_DIR_NAME)
}

pub fn default_config_path() -> PathBuf {
    default_config_dir().join(DEFAULT_CONFIG_FILE_NAME)
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    }

    if let Some(stripped) = path.strip_prefix("~/") {
        return dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(stripped);
    }

    PathBuf::from(path)
}

pub fn load_file_config(path: &Path) -> Result<FileConfig> {
    if !path.exists() {
        return Ok(FileConfig::default());
    }

    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;

    let cfg = serde_json::from_str::<FileConfig>(&content)
        .with_context(|| format!("failed to parse config file {}", path.display()))?;

    Ok(cfg)
}

pub fn save_file_config(path: &Path, config: &FileConfig) -> Result<()> {
    let dir = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(default_config_dir);

    fs::create_dir_all(&dir).context("failed to create config directory")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_perms = fs::Permissions::from_mode(0o700);
        let _ = fs::set_permissions(&dir, dir_perms);
    }

    let data = serde_json::to_string_pretty(config).context("failed to serialize config")?;
    fs::write(path, data)
        .with_context(|| format!("failed to write config file {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_perms = fs::Permissions::from_mode(0o600);
        let _ = fs::set_permissions(path, file_perms);
    }

    Ok(())
}

#[cfg(unix)]
pub fn enforce_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Some(dir) = path.parent() {
        if dir.exists() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }

    if path.exists() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
pub fn enforce_permissions(_path: &Path) {}

pub fn build_runtime_config(cli: &Cli) -> Result<RuntimeConfig> {
    let cfg_path = expand_tilde(&cli.config);
    let file_cfg = load_file_config(&cfg_path)?;
    enforce_permissions(&cfg_path);

    let api_url = cli
        .api_url
        .clone()
        .or(file_cfg.api_url.clone())
        .unwrap_or_else(|| crate::constants::DEFAULT_API_URL.to_string());

    let timeout = cli
        .timeout
        .or(file_cfg.timeout)
        .unwrap_or(crate::constants::DEFAULT_TIMEOUT_SECS);

    let api_key = cli.api_key.clone().or(file_cfg.api_key.clone());

    let chainlink_client_id = cli
        .chainlink_client_id
        .clone()
        .or(file_cfg.chainlink_ds.client_id);
    let chainlink_client_secret = cli
        .chainlink_client_secret
        .clone()
        .or(file_cfg.chainlink_ds.client_secret);
    let chainlink_api_key = cli
        .chainlink_api_key
        .clone()
        .or(file_cfg.chainlink_ds.api_key);

    let chainlink_secrets = match (
        chainlink_client_id,
        chainlink_client_secret,
        chainlink_api_key,
    ) {
        (Some(client_id), Some(client_secret), Some(api_key)) => Some(ChainlinkSecrets {
            client_id,
            client_secret,
            api_key,
        }),
        _ => None,
    };

    Ok(RuntimeConfig {
        api_url,
        timeout,
        api_key,
        config_path: cfg_path,
        chainlink_secrets,
    })
}
