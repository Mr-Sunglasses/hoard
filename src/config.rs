//! Settings, read once from the environment.

use std::{env, path::PathBuf, time::Duration};

#[derive(Clone, Debug)]
pub struct Config {
    pub models_dir: PathBuf,
    pub config_dir: PathBuf,
    pub listen: String,
    /// When set, every request needs HTTP Basic auth with this password (any username).
    pub app_password: Option<String>,
    /// HF_TOKEN from the server admin. Wins over a token saved from the UI.
    pub env_token: Option<String>,
    pub hf_endpoint: String,
    /// Extra host names Hoard may be reached under when it has no password (see guard.rs).
    pub allowed_hosts: Vec<String>,
    /// First wait before retrying a broken transfer; doubles every time.
    pub retry_delay: Duration,
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            models_dir: var("MODELS_DIR").unwrap_or_else(|| "/models".into()).into(),
            config_dir: var("CONFIG_DIR").unwrap_or_else(|| "/config".into()).into(),
            listen: var("LISTEN").unwrap_or_else(|| "0.0.0.0:8080".into()),
            // Not trimmed: spaces may be part of the password.
            app_password: env::var("APP_PASSWORD").ok().filter(|p| !p.is_empty()),
            env_token: var("HF_TOKEN"),
            hf_endpoint: var("HF_ENDPOINT")
                .unwrap_or_else(|| "https://huggingface.co".into())
                .trim_end_matches('/')
                .to_owned(),
            allowed_hosts: var("ALLOWED_HOSTS")
                .map(|v| v.split(',').map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()).collect())
                .unwrap_or_default(),
            retry_delay: Duration::from_secs(1),
        }
    }
}
