//! Telling someone who isn't looking at the page: NOTIFY_URL gets a message when a download ends,
//! an update appears, or a model disappears from Hugging Face.

use std::{sync::Arc, time::Duration};

use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::json;

use crate::{
    config::Config,
    error::{Error, Result},
};

const TIMEOUT: Duration = Duration::from_secs(10);
const ATTEMPTS: u32 = 3;

/// Every service wants its messages in another form.
#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Ntfy,
    Discord,
    Slack,
    /// Any other address gets plain JSON.
    Webhook,
}

pub struct Notifier {
    http: Client,
    target: Option<(Service, Url)>,
    retry_delay: Duration,
}

impl Notifier {
    pub fn new(config: &Config) -> Self {
        let target = config.notify_url.as_deref().and_then(|url| {
            let target = parse(url);
            if target.is_none() {
                // The address may hold a secret, so don't repeat it.
                tracing::error!("NOTIFY_URL isn't a web address, so there are no notifications");
            }
            target
        });
        let http = Client::builder()
            .user_agent(concat!("hoard/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .build()
            .expect("the HTTP client can be created");
        Self { http, target, retry_delay: config.retry_delay }
    }

    /// Where messages go, without the part of the address that may be secret.
    pub fn target(&self) -> Option<(Service, &str)> {
        self.target.as_ref().map(|(service, url)| (*service, url.host_str().unwrap_or("")))
    }

    /// Send in the background. Trouble only ends up in the log.
    pub fn send(self: &Arc<Self>, event: &'static str, message: String, repos: &[String]) {
        if self.target.is_none() {
            return;
        }
        let (this, repos) = (self.clone(), repos.to_vec());
        tokio::spawn(async move {
            for attempt in 1..=ATTEMPTS {
                match this.post(event, &message, &repos).await {
                    Ok(()) => return,
                    Err(err) if attempt == ATTEMPTS => tracing::warn!("Couldn't send a notification: {}", err.message),
                    Err(_) => tokio::time::sleep(this.retry_delay * 10 * attempt).await,
                }
            }
        });
    }

    pub async fn post(&self, event: &str, message: &str, repos: &[String]) -> Result<()> {
        let Some((service, url)) = &self.target else {
            return Err(Error::bad_request("NOTIFY_URL isn't set on the server"));
        };
        let request = self.http.post(url.clone());
        let request = match service {
            Service::Ntfy => request.header("Title", "Hoard").body(message.to_owned()),
            // Repo names come from strangers: they mustn't ping anyone.
            Service::Discord => request.json(&json!({ "content": message, "allowed_mentions": { "parse": [] } })),
            Service::Slack => request.json(&json!({ "text": message })),
            Service::Webhook => request.json(&json!({ "event": event, "message": message, "repos": repos })),
        };
        let trouble = |what: String| Error::new(axum::http::StatusCode::BAD_GATEWAY, what);
        let response = request.send().await.map_err(|err| {
            // Without the address, which may be secret.
            trouble(format!("Can't reach the address in NOTIFY_URL: {}", err.without_url()))
        })?;
        let status = response.status();
        if status.is_success() { Ok(()) } else { Err(trouble(format!("The address in NOTIFY_URL answered {status}"))) }
    }
}

/// "ntfy+http://10.0.0.5/models" says which service it is; otherwise the host name does.
fn parse(text: &str) -> Option<(Service, Url)> {
    let (named, address) = match text.split_once('+') {
        Some(("ntfy", rest)) => (Some(Service::Ntfy), rest),
        Some(("discord", rest)) => (Some(Service::Discord), rest),
        Some(("slack", rest)) => (Some(Service::Slack), rest),
        _ => (None, text),
    };
    let url = Url::parse(address).ok().filter(|url| matches!(url.scheme(), "http" | "https"))?;
    let host = url.host_str()?;
    let service = named.unwrap_or(match host {
        "discord.com" | "discordapp.com" => Service::Discord,
        "hooks.slack.com" => Service::Slack,
        _ if host.split('.').next() == Some("ntfy") => Service::Ntfy,
        _ => Service::Webhook,
    });
    Some((service, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_are_recognised() {
        let service = |url| parse(url).map(|(service, _)| service);
        for (url, expected) in [
            ("https://ntfy.sh/my-models", Some(Service::Ntfy)),
            ("http://ntfy/models", Some(Service::Ntfy)),
            ("ntfy+http://10.0.0.5:8000/models", Some(Service::Ntfy)),
            ("https://discord.com/api/webhooks/1/x", Some(Service::Discord)),
            ("https://hooks.slack.com/services/x", Some(Service::Slack)),
            ("http://homeassistant.local:8123/api/webhook/a+b", Some(Service::Webhook)),
            ("ntfy.sh/models", None),
            ("file:///etc/passwd", None),
        ] {
            assert_eq!(service(url), expected, "{url}");
        }
    }
}
