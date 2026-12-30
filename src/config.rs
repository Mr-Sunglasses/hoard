//! Settings, read once from the environment.

use std::{env, net::IpAddr, path::PathBuf, time::Duration};

use ipnet::IpNet;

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
    /// Extra host names Hoard may be reached under ("*.example.com" allowed, "*" = any).
    pub allowed_hosts: Vec<String>,
    /// Reverse proxies whose X-Forwarded-For header is believed, so the password lockout sees each
    /// visitor's own address instead of the proxy's.
    pub trusted_proxies: Vec<IpNet>,
    /// How many downloads run at once; the rest wait in a queue.
    pub max_parallel_downloads: usize,
    /// Space always kept free on the models disk. Downloads that would eat into it are refused.
    pub min_free_bytes: u64,
    /// Old versions to keep per model when updating. None keeps them all.
    pub keep_versions: Option<usize>,
    /// How often to ask Hugging Face about the models on the shelf. Zero means never.
    pub check_every: Duration,
    /// Download files other programs ask for when they aren't on the shelf.
    pub fetch_missing: bool,
    /// All downloads together stay below this many bytes per second. None means no limit.
    pub max_speed: Option<u64>,
    /// Where to send notifications.
    pub notify_url: Option<String>,
    /// The unit all retry delays are based on (one second, except in tests).
    pub retry_delay: Duration,
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// A comma-separated setting.
fn list(name: &str) -> Vec<String> {
    let value = var(name).unwrap_or_default();
    value.split(',').map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty()).collect()
}

fn number(name: &str, default: u64) -> u64 {
    var(name).map_or(default, |v| {
        v.parse().unwrap_or_else(|_| {
            tracing::error!("{name} should be a whole number, not {v:?}; using {default}");
            default
        })
    })
}

fn switch(name: &str) -> bool {
    match var(name).map(|v| v.to_lowercase()).as_deref() {
        None | Some("false" | "no" | "off" | "0") => false,
        Some("true" | "yes" | "on" | "1") => true,
        Some(other) => {
            tracing::error!("{name} should be true or false, not {other:?}; using false");
            false
        }
    }
}

/// Megabytes per second; 0 means no limit.
fn speed(value: Option<&str>) -> Option<u64> {
    let value = value?;
    match value.parse::<f64>() {
        Ok(mb) if mb.is_finite() && mb >= 0.0 => (mb > 0.0).then(|| ((mb * 1048576.0) as u64).max(1024)),
        _ => {
            tracing::error!("MAX_SPEED_MB should be a number, not {value:?}; downloading without a limit");
            None
        }
    }
}

/// "all" or a number. A typo must not delete anything, so it means "all" too.
fn keep_versions(value: Option<&str>) -> Option<usize> {
    let value = value.filter(|v| !v.eq_ignore_ascii_case("all"))?;
    value.parse().inspect_err(|_| tracing::error!("KEEP_VERSIONS should be \"all\" or a number, not {value:?}")).ok()
}

/// "10.0.0.5" or "172.16.0.0/12"
fn network(text: &str) -> Option<IpNet> {
    let parsed = text.parse().ok().or_else(|| text.parse::<IpAddr>().ok().map(IpNet::from));
    if parsed.is_none() {
        tracing::error!("Ignoring {text:?} in TRUSTED_PROXIES: not an IP address or network");
    }
    parsed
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
            allowed_hosts: list("ALLOWED_HOSTS"),
            trusted_proxies: list("TRUSTED_PROXIES").iter().filter_map(|p| network(p)).collect(),
            max_parallel_downloads: number("MAX_PARALLEL_DOWNLOADS", 2).max(1) as usize,
            min_free_bytes: number("MIN_FREE_GB", 2) << 30,
            keep_versions: keep_versions(var("KEEP_VERSIONS").as_deref()),
            check_every: Duration::from_secs(number("CHECK_EVERY_HOURS", 24).saturating_mul(3600)),
            fetch_missing: switch("FETCH_MISSING"),
            max_speed: speed(var("MAX_SPEED_MB").as_deref()),
            notify_url: var("NOTIFY_URL"),
            retry_delay: Duration::from_secs(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_to_keep() {
        assert_eq!(
            [None, Some("ALL"), Some("x"), Some("0"), Some("3")].map(keep_versions),
            [None, None, None, Some(0), Some(3)]
        );
    }

    #[test]
    fn speeds() {
        assert_eq!(
            [None, Some("0"), Some("2"), Some("0.5"), Some("fast"), Some("-1"), Some("inf")].map(speed),
            [None, None, Some(2 << 20), Some(1 << 19), None, None, None]
        );
    }

    #[test]
    fn networks() {
        assert_eq!(network("10.0.0.5"), Some("10.0.0.5/32".parse().unwrap()));
        assert_eq!(network("172.16.0.0/12"), Some("172.16.0.0/12".parse().unwrap()));
        assert_eq!(network("nonsense"), None);
    }
}
